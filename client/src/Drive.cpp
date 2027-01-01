#include "Drive.h"

#include "Gates.h"
#include "ScriptArgs.h"

#include <chrono>
#include <cmath>
#include <cstdlib>
#include <functional>
#include <optional>
#include <sstream>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::drive
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		using ArgFn = std::function<void(RE::BSScrapArray<RE::BSScript::Variable>&)>;

		enum class Mode { kIdle, kGoto, kActivate, kFollow };

		struct State
		{
			Mode              mode{ Mode::kIdle };
			RE::FormID        actor{ 0x14 };  // who is driven: the player, or a spawned NPC
			RE::FormID        target{};       // goto/activate/follow: the reference (0 = a point)
			RE::NiPoint3      point;
			bool              aiDriven{ false };
			float             speed{ 1.0f };  // PathToReference's walk/run fraction
			Clock::time_point began, legBegan, lastSample, lastProgress, activatedAt, nextRepath;
			RE::NiPoint3      samplePos;
			int               legs{ 0 }, stucks{ 0 }, failures{ 0 };
			float             startDist{ 0 };
			bool              legActive{ false };
			bool              legGotResult{ false };
			bool              legResult{ false };
			RE::ObjectRefHandle marker;
			bool              activated{ false };
			bool              menuChecked{ true };
		};
		State g_s;
		int   g_gen = 0;

		float Dist(const RE::NiPoint3& a, const RE::NiPoint3& b) { return a.GetDistance(b); }
		float Dist2D(const RE::NiPoint3& a, const RE::NiPoint3& b) { return std::hypot(a.x - b.x, a.y - b.y); }
		double Since(Clock::time_point t) { return std::chrono::duration<double>(Clock::now() - t).count(); }

		class FnArgs : public RE::BSScript::IFunctionArguments
		{
		public:
			explicit FnArgs(ArgFn a_fn) :
				_fn(std::move(a_fn)) {}
			bool operator()(RE::BSScrapArray<RE::BSScript::Variable>& a_dst) const override
			{
				_fn(a_dst);
				return true;
			}

		private:
			ArgFn _fn;
		};

		// The result of a latent native (PathToReference returns when the path ends: arrival, or failure).
		class Result : public RE::BSScript::IStackCallbackFunctor
		{
		public:
			explicit Result(int a_gen) :
				_gen(a_gen) {}
			void operator()(RE::BSScript::Variable a_result) override
			{
				if (_gen == g_gen) {
					g_s.legResult = a_result.IsBool() ? a_result.GetBool() : true;
					g_s.legGotResult = true;
				}
			}
			void SetObject(const RE::BSTSmartPointer<RE::BSScript::Object>&) override {}

		private:
			int _gen;
		};

		class Nothing : public RE::BSScript::IStackCallbackFunctor
		{
		public:
			void operator()(RE::BSScript::Variable) override {}
			void SetObject(const RE::BSTSmartPointer<RE::BSScript::Object>&) override {}
		};

		bool CallStatic(const char* a_class, const char* a_method, ArgFn a_args)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			if (!vm) {
				return false;
			}
			FnArgs                                                   args(std::move(a_args));
			RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> cb = RE::make_smart<Nothing>();
			return vm->DispatchStaticCall(a_class, a_method, &args, cb);
		}

		bool CallMethod(RE::TESForm* a_self, const char* a_method, ArgFn a_args, RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> a_cb)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			if (!vm || !a_self) {
				return false;
			}
			RE::BSScript::Variable self;
			RE::BSScript::PackHandle(&self, a_self, static_cast<RE::VMTypeID>(a_self->GetFormType()));
			auto     object = self.GetObject();
			FnArgs   args(std::move(a_args));
			return object && vm->DispatchMethodCall(object, a_method, &args, a_cb);
		}

		RE::TESObjectREFR* Ref(RE::FormID a_id) { return a_id == 0x14 ? RE::PlayerCharacter::GetSingleton() : RE::TESForm::LookupByID<RE::TESObjectREFR>(a_id); }
		RE::Actor*         Driven() { auto* r = Ref(g_s.actor); return r ? r->As<RE::Actor>() : nullptr; }

		void SetAIDriven(bool a_on)
		{
			if (g_s.actor != 0x14) {
				return;  // an NPC's AI is the engine's already
			}
			const bool ok = CallStatic("Game", "SetPlayerAIDriven", [a_on](auto& d) {
				d.resize(1);
				d[0].SetBool(a_on);
			});
			g_s.aiDriven = a_on;
			logger::info("drive: SetPlayerAIDriven({}) {}", a_on, ok ? "dispatched" : "NOT DISPATCHED");
		}

		void DropMarker()
		{
			if (auto m = g_s.marker.get()) {
				m->Disable();
				m->SetDelete(true);
			}
			g_s.marker.reset();
		}

		// An XMarker where a leg should end (placed beside the driven actor so it is in the loaded cell, then set to the spot).
		RE::TESObjectREFR* MakeMarker(const RE::NiPoint3& a_at)
		{
			auto* who = Ref(g_s.actor);
			auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(0x0000003B);  // XMarker
			if (!who || !base) {
				return nullptr;
			}
			DropMarker();
			auto m = who->PlaceObjectAtMe(base, false);
			if (!m) {
				return nullptr;
			}
			m->SetPosition(a_at);
			g_s.marker = m->GetHandle();
			return m.get();
		}

		RE::NiPoint3 Goal()
		{
			if (g_s.target) {
				if (auto* r = Ref(g_s.target)) {
					return r->GetPosition();
				}
			}
			return g_s.point;
		}

		// One leg: PathToReference (latent) to the reference itself when it is the goal and near enough to be loaded,
		// else to a marker at the point (or at most kLeg units toward it, the loaded grid's reach).
		constexpr float kLeg = 5000.0f;
		void            StartLeg()
		{
			auto* who = Driven();
			if (!who) {
				return;
			}
			RE::TESObjectREFR* dest = nullptr;
			const RE::NiPoint3 goal = Goal(), here = who->GetPosition();
			const float        d = Dist2D(here, goal);
			if (g_s.target && d <= kLeg) {
				dest = Ref(g_s.target);
			}
			if (!dest) {
				RE::NiPoint3 wp = goal;
				if (d > kLeg) {
					const float k = kLeg / d;
					wp = { here.x + (goal.x - here.x) * k, here.y + (goal.y - here.y) * k, here.z + (goal.z - here.z) * k };
				}
				dest = MakeMarker(wp);
			}
			if (!dest) {
				logger::warn("drive: no destination reference for a leg");
				++g_s.failures;
				return;
			}
			++g_gen;
			g_s.legGotResult = false;
			g_s.legActive = true;
			g_s.legBegan = Clock::now();
			++g_s.legs;
			const RE::FormID did = dest->GetFormID();
			const float      sp = g_s.speed;
			RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> cb = RE::make_smart<Result>(g_gen);
			const bool ok = CallMethod(who, "PathToReference", [did, sp](auto& dst) {
				dst.resize(2);
				script::PackForm(dst[0], did, script::ParamType("PathToReference", 0), gates::Get().scriptArgTypes);  // (r994)
				dst[1].SetFloat(sp);
			}, cb);
			logger::info("drive: leg {} to {:08X} ({:.0f},{:.0f},{:.0f}) from ({:.0f},{:.0f},{:.0f}), {:.0f} units, speed {:.2f}: {}", g_s.legs, did,
				dest->GetPositionX(), dest->GetPositionY(), dest->GetPositionZ(), here.x, here.y, here.z, Dist(here, goal), sp, ok ? "PathToReference dispatched" : "NOT DISPATCHED");
			if (!ok) {
				++g_s.failures;
				g_s.legActive = false;
			}
		}

		void Finish(const char* a_why)
		{
			logger::info("drive: {} after {:.1f} s, {} legs, {} stuck, {} path failures", a_why, Since(g_s.began), g_s.legs, g_s.stucks, g_s.failures);
			g_s.mode = Mode::kIdle;
			g_s.legActive = false;
			DropMarker();
		}

		void Begin(Mode a_mode)
		{
			auto* who = Driven();
			g_s.mode = a_mode;
			g_s.began = g_s.lastSample = g_s.lastProgress = Clock::now();
			g_s.samplePos = who->GetPosition();
			g_s.legs = g_s.stucks = g_s.failures = 0;
			g_s.activated = false;
			g_s.nextRepath = Clock::now();
			g_s.startDist = Dist(who->GetPosition(), Goal());
			if (g_s.actor == 0x14 && !g_s.aiDriven) {
				SetAIDriven(true);
			}
			++g_gen;  // a previous leg's late result no longer counts
			StartLeg();
		}

		void Stop()
		{
			++g_gen;
			g_s.legActive = false;
			if (g_s.aiDriven) {
				SetAIDriven(false);
			}
			DropMarker();
			g_s.mode = Mode::kIdle;
		}

		std::string Status()
		{
			auto* who = Driven();
			if (!who) {
				return "no driven actor";
			}
			const char* modes[] = { "idle", "goto", "activate", "follow" };
			const auto  p = who->GetPosition(), g = Goal();
			return std::format("actor {:08X} mode {} aiDriven {} pos ({:.0f},{:.0f},{:.0f}) goal ({:.0f},{:.0f},{:.0f}) dist {:.0f} legs {} stuck {} failures {} pathing {}", g_s.actor,
				modes[static_cast<int>(g_s.mode)], g_s.aiDriven, p.x, p.y, p.z, g.x, g.y, g.z, Dist(p, g), g_s.legs, g_s.stucks, g_s.failures, who->IsPathing());
		}
	}

	bool Active() { return g_s.mode != Mode::kIdle; }

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!drive", 0) != 0) {
			return false;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!player || !player->Is3DLoaded()) {
			logger::warn("drive: no player yet");
			return true;
		}
		std::istringstream in(a_cmd.substr(6));
		std::string        verb;
		in >> verb;
		const auto hex = [](const std::string& s) { return static_cast<RE::FormID>(std::strtoul(s.c_str(), nullptr, 16)); };
		const auto oneRef = [&](RE::FormID& out) {
			std::string s;
			in >> s;
			if (!Ref(hex(s))) {
				logger::warn("drive: {}: no such reference", s);
				return false;
			}
			out = hex(s);
			return true;
		};
		if (!Driven()) {
			g_s.actor = 0x14;
		}
		if (verb == "goto") {
			std::vector<std::string> t;
			for (std::string s; in >> s;) {
				t.push_back(s);
			}
			if (t.size() == 1 && Ref(hex(t[0]))) {
				g_s.target = hex(t[0]);
			} else if (t.size() == 3) {
				g_s.target = 0;
				g_s.point = { std::strtof(t[0].c_str(), nullptr), std::strtof(t[1].c_str(), nullptr), std::strtof(t[2].c_str(), nullptr) };
			} else {
				logger::warn("drive: goto <x> <y> <z> | <refid>");
				return true;
			}
			logger::info("drive: goto '{}' starting", a_cmd.substr(11));
			Begin(Mode::kGoto);
		} else if (verb == "activate") {
			if (oneRef(g_s.target)) {
				logger::info("drive: activate {:08X} ({}) starting", g_s.target, Ref(g_s.target)->GetName());
				Begin(Mode::kActivate);
			}
		} else if (verb == "follow") {
			if (oneRef(g_s.target)) {
				logger::info("drive: follow {:08X} ({}) starting", g_s.target, Ref(g_s.target)->GetName());
				Begin(Mode::kFollow);
			}
		} else if (verb == "npc") {
			std::string s;
			in >> s;
			auto* base = RE::TESForm::LookupByID<RE::TESNPC>(hex(s));
			if (!base) {
				logger::warn("drive: npc {}: no such actor base", s);
				return true;
			}
			Stop();
			auto ref = player->PlaceObjectAtMe(base, false);
			if (!ref) {
				logger::warn("drive: npc {}: PlaceObjectAtMe gave nothing", s);
				return true;
			}
			ref->SetPosition(player->GetPositionX() + 120.0f, player->GetPositionY(), player->GetPositionZ());
			g_s.actor = ref->GetFormID();
			logger::info("drive: spawned '{}' as {:08X}; now driving it", base->GetName(), g_s.actor);
		} else if (verb == "self") {
			Stop();
			g_s.actor = 0x14;
			logger::info("drive: driving the player");
		} else if (verb == "speed") {
			std::string s;
			in >> s;
			g_s.speed = s == "walk" ? 0.0f : s == "run" ? 1.0f : std::strtof(s.c_str(), nullptr);
			logger::info("drive: speed {:.2f}", g_s.speed);
		} else if (verb == "stop") {
			Stop();
			logger::info("drive: stopped; control back ({})", Status());
		} else if (verb == "near") {  // dev: "near [radius]": doors and actors around the driven actor (the ids to goto/activate/follow)
			float radius = 2500.0f;
			in >> radius;
			auto*       who = Ref(g_s.actor);
			int         n = 0;
			std::string out;
			RE::TES::GetSingleton()->ForEachReferenceInRange(who, radius, [&](RE::TESObjectREFR* r) {
				auto* b = r->GetBaseObject();
				if (r == who || !b || r->IsDisabled() || n > 40) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const bool door = b->Is(RE::FormType::Door), npc = r->As<RE::Actor>() != nullptr;
				if (door || npc) {
					++n;
					out += std::format("\n  {:08X} {} '{}' {:.0f} at ({:.0f},{:.0f},{:.0f}){}", r->GetFormID(), npc ? "actor" : "door", r->GetName(), Dist(r->GetPosition(), who->GetPosition()),
						r->GetPositionX(), r->GetPositionY(), r->GetPositionZ(), door && r->extraList.GetByType<RE::ExtraTeleport>() ? " LOAD" : "");
				}
				return RE::BSContainer::ForEachResult::kContinue;
			});
			logger::info("drive: near {:.0f} of {:08X}:{}", radius, g_s.actor, out);
		} else if (verb == "ai") {  // dev: the AI-driven flag alone
			std::string s;
			in >> s;
			SetAIDriven(s == "on");
		} else {
			logger::info("drive: {}", Status());
		}
		return true;
	}

	void Update()
	{
		if (g_s.mode == Mode::kIdle) {
			return;
		}
		auto* who = Driven();
		if (!who || !who->Is3DLoaded() || !who->GetParentCell()) {
			return;
		}
		const auto  here = who->GetPosition();
		const auto  goal = Goal();
		const float d3 = Dist(here, goal), d2 = Dist2D(here, goal);
		const float reach = g_s.mode == Mode::kActivate ? 150.0f : g_s.mode == Mode::kFollow ? 250.0f : 120.0f;

		if (g_s.mode == Mode::kActivate && g_s.activated) {
			if (!g_s.menuChecked && Since(g_s.activatedAt) > 1.5) {
				g_s.menuChecked = true;
				auto* ui = RE::UI::GetSingleton();
				logger::info("drive: 1.5 s after activating {:08X}: dialogue menu {}, barter {}, container {}, loading {}, pos ({:.0f},{:.0f},{:.0f})", g_s.target,
					ui && ui->IsMenuOpen("Dialogue Menu"), ui && ui->IsMenuOpen("BarterMenu"), ui && ui->IsMenuOpen("ContainerMenu"), ui && ui->IsMenuOpen("Loading Menu"), here.x, here.y, here.z);
			}
			if (Since(g_s.activatedAt) > 2.0) {
				Finish("activation done");
			}
			return;
		}

		if (g_s.mode != Mode::kFollow && d2 <= reach && std::abs(here.z - goal.z) < 200.0f) {
			logger::info("drive: ARRIVED {:.1f} s, {:.0f} units from the goal (start {:.0f}), pos ({:.0f},{:.0f},{:.0f})", Since(g_s.began), d3, g_s.startDist, here.x, here.y, here.z);
			if (g_s.mode == Mode::kActivate) {
				auto*      r = Ref(g_s.target);
				const bool ok = r && r->ActivateRef(who, 0, nullptr, 1, false);
				logger::info("drive: activate {:08X} '{}': {}", g_s.target, r ? r->GetName() : "", ok ? "done" : "refused");
				g_s.activated = true;
				g_s.menuChecked = false;
				g_s.activatedAt = Clock::now();
				g_s.legActive = false;
				return;
			}
			Finish("goto done");
			return;
		}

		// Progress once a second: a leg that does not move the actor is stuck.
		if (Since(g_s.lastSample) >= 1.0) {
			const float moved = Dist2D(here, g_s.samplePos);
			g_s.samplePos = here;
			g_s.lastSample = Clock::now();
			if (moved > 30.0f) {
				g_s.lastProgress = Clock::now();
			} else if (Since(g_s.lastProgress) >= 6.0 && (g_s.legActive || g_s.mode == Mode::kFollow)) {
				++g_s.stucks;
				g_s.lastProgress = Clock::now();
				logger::warn("drive: STUCK at ({:.0f},{:.0f},{:.0f}) {:.0f} units from the goal, {:.1f} s in; pathing {}", here.x, here.y, here.z, d3, Since(g_s.began), who->IsPathing());
			}
			if (Since(g_s.began) > 600.0) {
				Finish("TIMEOUT");
				return;
			}
		}

		// The latent call came back: arrival at the leg's end (go on if the goal is farther) or a failed path.
		if (g_s.legActive && g_s.legGotResult) {
			g_s.legActive = false;
			logger::info("drive: leg {} returned {} after {:.1f} s; {:.0f} units to go", g_s.legs, g_s.legResult, Since(g_s.legBegan), d3);
			if (!g_s.legResult) {
				++g_s.failures;
				logger::warn("drive: PATH FAILURE on leg {} (PathToReference false) {:.0f} units from the goal", g_s.legs, d3);
			}
			g_s.nextRepath = Clock::now() + std::chrono::milliseconds(g_s.legResult ? 100 : 1500);
		}
		if (!g_s.legActive && Clock::now() >= g_s.nextRepath) {
			if (g_s.failures >= 5 && g_s.mode != Mode::kFollow) {
				Finish("GAVE UP: path failures");
				return;
			}
			StartLeg();
		}
	}
}
