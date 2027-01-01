#include "Trace.h"
#include "MainThread.h"

#include <atomic>
#include <chrono>
#include <cmath>
#include <format>
#include <fstream>
#include <thread>
#include <vector>

namespace shieldkin::trace
{
	namespace
	{
		constexpr std::size_t kMaxActors = 64;
		constexpr std::size_t kMaxChecked = 128;
		constexpr std::size_t kMaxObjs = 1500;
		constexpr std::uintmax_t kMaxBytes = 64ull << 20;

		struct Cand
		{
			RE::ObjectRefHandle h;
			std::uint32_t       id{};
			RE::NiPoint3        pos;
			float               rz{};
			int                 state{ -1 };
		};

		std::atomic<bool>  g_on{ false };
		std::atomic<bool>  g_thread{ false };
		std::atomic<float> g_radius{ 3000.0f };
		bool               g_cam{ false };  // "!trace on <radius> cam": the frames carry the head, the aim ray and the picks (a capture run's, tools/linux/gym/capture.py)
		// (game thread only below)
		std::ofstream      g_out;
		std::uintmax_t     g_bytes{};
		std::uint32_t      g_cell{};
		std::vector<Cand>  g_cands;
		std::size_t        g_next{};
		bool               g_header{ true };

		std::string Path()
		{
			const char* name = std::getenv("SHIELDKIN_NAME");
			return name && *name ? std::format("Data/SKSE/Plugins/ShieldKin-trace-{}.jsonl", name) : "Data/SKSE/Plugins/ShieldKin-trace.jsonl";
		}

		std::string Quoted(std::string_view a_s)
		{
			std::string out = "\"";
			for (const char c : a_s) {
				if (c == '"' || c == '\\') {
					out += '\\';
				}
				if (static_cast<unsigned char>(c) >= 0x20) {
					out += c;
				}
			}
			return out + "\"";
		}

		long long Now() { return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count(); }

		const char* TypeName(RE::FormType a_t)
		{
			switch (a_t) {
			case RE::FormType::Door: return "DOOR";
			case RE::FormType::Activator: return "ACTI";
			case RE::FormType::TalkingActivator: return "TACT";
			case RE::FormType::Container: return "CONT";
			case RE::FormType::Furniture: return "FURN";
			case RE::FormType::MovableStatic: return "MSTT";
			case RE::FormType::Hazard: return "HAZD";
			case RE::FormType::Misc: return "MISC";
			case RE::FormType::Weapon: return "WEAP";
			case RE::FormType::Armor: return "ARMO";
			case RE::FormType::Book: return "BOOK";
			case RE::FormType::AlchemyItem: return "ALCH";
			case RE::FormType::Ingredient: return "INGR";
			case RE::FormType::KeyMaster: return "KEYM";
			case RE::FormType::SoulGem: return "SLGM";
			case RE::FormType::Scroll: return "SCRL";
			case RE::FormType::Ammo: return "AMMO";
			default: return nullptr;
			}
		}

		int State(RE::TESObjectREFR* a_ref)
		{
			int s = 0;
			if (a_ref->GetBaseObject() && a_ref->GetBaseObject()->GetFormType() == RE::FormType::Door) {
				s = static_cast<int>(RE::BGSOpenCloseForm::GetOpenState(a_ref));
			}
			return s + (a_ref->IsDisabled() ? 8 : 0);
		}

		void Emit(const std::string& a_line)
		{
			if (!g_out.is_open()) {
				return;
			}
			g_out << a_line << '\n';
			g_out.flush();
			g_bytes += a_line.size() + 1;
			if (g_bytes > kMaxBytes) {
				logger::info("trace: {} MB written, stopping", g_bytes >> 20);
				g_on = false;
				g_out.close();
			}
		}

		void Header(RE::PlayerCharacter* a_player)
		{
			g_cands.clear();
			g_next = 0;
			const float r = g_radius.load();
			const auto  me = a_player->GetPosition();
			std::string objs;
			auto        visit = [&](RE::TESObjectREFR* a_ref) {
				if (g_cands.size() >= kMaxObjs) {
					return RE::BSContainer::ForEachResult::kStop;
				}
				if (!a_ref || a_ref->IsDeleted() || a_ref->As<RE::Actor>() || a_ref->GetPosition().GetDistance(me) > r) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				auto* base = a_ref->GetBaseObject();
				const char* tn = base ? TypeName(base->GetFormType()) : nullptr;
				if (!tn) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const auto p = a_ref->GetPosition();
				const auto lo = a_ref->GetBoundMin();
				const auto hi = a_ref->GetBoundMax();
				const auto rz = a_ref->GetAngleZ();
				objs += std::format("{}{{\"id\":\"{:08X}\",\"base\":\"{:08X}\",\"type\":\"{}\",\"x\":{:.0f},\"y\":{:.0f},\"z\":{:.0f},\"rz\":{:.3f},\"b\":[{:.0f},{:.0f},{:.0f},{:.0f},{:.0f},{:.0f}],\"s\":{}}}",
					objs.empty() ? "" : ",", a_ref->GetFormID(), base->GetFormID(), tn, p.x, p.y, p.z, rz, lo.x, lo.y, lo.z, hi.x, hi.y, hi.z, State(a_ref));
				g_cands.push_back({ a_ref->CreateRefHandle(), a_ref->GetFormID(), p, rz, State(a_ref) });
				return RE::BSContainer::ForEachResult::kContinue;
			};
			auto* cell = a_player->GetParentCell();
			if (cell && cell->IsInteriorCell()) {
				cell->ForEachReference(visit);
			} else if (auto* tes = RE::TES::GetSingleton()) {
				tes->ForEachReferenceInRange(a_player, r, visit);
			}
			g_cell = cell ? cell->GetFormID() : 0;
			Emit(std::format("{{\"k\":\"hdr\",\"t\":{},\"cell\":\"{:08X}\",\"world\":\"{:X}\",\"r\":{:.0f},\"objs\":[{}]}}", Now(), g_cell,
				a_player->GetWorldspace() ? a_player->GetWorldspace()->GetFormID() : 0u, r, objs));
		}

		int Flags(RE::Actor* a_actor, RE::PlayerCharacter* a_player)
		{
			int f = 0;
			if (a_actor->IsDead()) f |= 1;
			if (a_actor->IsInCombat()) f |= 2;
			if (a_actor != a_player && a_actor->IsHostileToActor(a_player)) f |= 4;
			if (auto* st = a_actor->AsActorState()) {
				if (st->IsSneaking()) f |= 8;
				if (st->IsWeaponDrawn()) f |= 16;
				if (st->IsBleedingOut()) f |= 32;
				if (st->GetSitSleepState() == RE::SIT_SLEEP_STATE::kIsSitting) f |= 64;
			}
			if (auto* race = a_actor->GetRace(); race && race->HasKeywordString("ActorTypeNPC")) f |= 128;
			return f;
		}

		// The frame's "c", "w", "pk" (Trace.h): what the player's eye and hand are doing, for the human-readable composite (tools/linux/gym/composite.py).
		std::string CamFields(RE::PlayerCharacter* a_player)
		{
			auto* vr = a_player->GetVRNodeData();
			if (!vr) {
				return {};
			}
			std::string out;
			if (const auto* n = vr->HmdNode ? static_cast<const RE::NiAVObject*>(vr->HmdNode.get()) : static_cast<const RE::NiAVObject*>(vr->UprightHmdNode.get())) {
				const auto& t = n->world.translate;
				const auto& r = n->world.rotate;
				out += std::format(",\"c\":[{:.1f},{:.1f},{:.1f},{:.3f},{:.3f},{:.3f},{:.3f},{:.3f},{:.3f},{:.3f},{:.3f},{:.3f}]", t.x, t.y, t.z,
					r.entry[0][0], r.entry[1][0], r.entry[2][0], r.entry[0][1], r.entry[1][1], r.entry[2][1], r.entry[0][2], r.entry[1][2], r.entry[2][2]);
			}
			// the using hand (player+0x6D4: 1 = right, as Eyes.cpp): its ray as PickCrosshairReference casts it (docs/re/INTERACTION.md: origin the aim node, direction its Y)
			const auto  main = *reinterpret_cast<const std::uint32_t*>(reinterpret_cast<const std::uint8_t*>(a_player) + 0x6D4);
			const auto* aim = main == 0 ? vr->SecondaryMagicAimNode.get() : vr->PrimaryMagicAimNode.get();
			if (aim) {
				const auto& t = aim->world.translate;
				const auto& r = aim->world.rotate;
				out += std::format(",\"w\":[{},{:.1f},{:.1f},{:.1f},{:.3f},{:.3f},{:.3f}]", main == 0 ? 0 : 1, t.x, t.y, t.z, r.entry[0][1], r.entry[1][1], r.entry[2][1]);
			}
			if (const auto* pick = RE::CrosshairPickData::GetSingleton()) {
				const auto* raw = reinterpret_cast<const std::uint8_t*>(pick);
				std::string l;
				for (int d = 0; d < 3; ++d) {
					auto        ref = pick->target[d].get();
					const float dist = *reinterpret_cast<const float*>(raw + 0x68 + 4 * d);  // (hit distance: docs/re/INTERACTION.md)
					const auto& hit = pick->collisionPoint[d];
					l += std::format("{}[\"{:08X}\",{},{:.1f},{:.0f},{:.0f},{:.0f}]", d ? "," : "", ref ? ref->GetFormID() : 0u, Quoted(ref ? ref->GetName() : ""), dist, hit.x, hit.y, hit.z);
				}
				out += ",\"pk\":[" + l + "]";
			}
			return out;
		}

		void Frame()
		{
			if (!g_on) {
				return;
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!player || !player->Is3DLoaded()) {
				return;
			}
			auto* cell = player->GetParentCell();
			if (g_header || (cell ? cell->GetFormID() : 0u) != g_cell) {
				g_header = false;
				Header(player);
			}
			const float r = g_radius.load();
			const auto  me = player->GetPosition();
			std::string a;
			std::size_t n = 0;
			for (const auto& h : RE::ProcessLists::GetSingleton()->highActorHandles) {
				if (n >= kMaxActors) {
					break;
				}
				auto act = h.get();
				if (!act || act.get() == player || act->GetPosition().GetDistance(me) > r) {
					continue;
				}
				const auto p = act->GetPosition();
				auto*      base = act->GetActorBase();
				a += std::format("{}[\"{:08X}\",\"{:08X}\",{:.0f},{:.0f},{:.0f},{:.2f},{}]", a.empty() ? "" : ",", act->GetFormID(), base ? base->GetFormID() : 0u,
					p.x, p.y, p.z, act->GetAngleZ(), Flags(act.get(), player));
				++n;
			}
			std::string m;
			for (std::size_t i = 0; i < kMaxChecked && i < g_cands.size(); ++i) {
				auto& c = g_cands[g_next];
				g_next = (g_next + 1) % g_cands.size();
				auto ref = c.h.get();
				if (!ref) {
					continue;
				}
				const auto p = ref->GetPosition();
				const auto rz = ref->GetAngleZ();
				const int  s = State(ref.get());
				if (p.GetDistance(c.pos) < 2.0f && std::abs(rz - c.rz) < 0.02f && s == c.state) {
					continue;
				}
				c.pos = p, c.rz = rz, c.state = s;
				m += std::format("{}[\"{:08X}\",{:.0f},{:.0f},{:.0f},{:.2f},{}]", m.empty() ? "" : ",", c.id, p.x, p.y, p.z, rz, s);
			}
			Emit(std::format("{{\"k\":\"f\",\"t\":{},\"p\":[{:.0f},{:.0f},{:.0f},{:.2f},{}],\"a\":[{}],\"m\":[{}]{}}}", Now(), me.x, me.y, me.z, player->GetAngleZ(),
				Flags(player, player), a, m, g_cam ? CamFields(player) : std::string{}));
		}
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!trace", 0) != 0) {
			return false;
		}
		if (a_cmd.rfind("!trace on", 0) == 0) {
			float r = a_cmd.size() > 10 ? std::strtof(a_cmd.c_str() + 10, nullptr) : 3000.0f;
			r = r < 500.0f ? 3000.0f : (std::min)(r, 8000.0f);
			g_radius = r;
			g_cam = a_cmd.find(" cam") != std::string::npos;
			// (the bridge runs this on the game thread: the file and the candidates are only touched here and in Frame)
			g_out.close();
			g_out.open(Path(), std::ios::trunc);
			g_bytes = 0;
			g_header = true;
			g_on = true;
			if (!g_thread.exchange(true)) {
				std::thread([] {
					for (;;) {
						std::this_thread::sleep_for(std::chrono::milliseconds(100));
						if (g_on) {
							// (reads actors: the main thread, not SKSE VR's worker)
							mainthread::PostLatest("trace.Frame", mainthread::Kind::kRead, [] {
								try {
									Frame();
								} catch (...) {
								}
							});
						}
					}
				}).detach();
			}
			logger::info("console: trace on, radius {:.0f}, to {}", r, Path());
		} else if (a_cmd == "!trace off") {
			g_on = false;
			g_out.close();
			g_cands.clear();
			logger::info("console: trace off ({} KB written)", g_bytes >> 10);
		} else {
			logger::info("console: trace {}, radius {:.0f}, {} candidates, {} KB", g_on ? "on" : "off", g_radius.load(), g_cands.size(), g_bytes >> 10);
		}
		return true;
	}
}
