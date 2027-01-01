#include "Dm.h"

#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "Quests.h"
#include "Replica.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "Unresolved.h"

#include "sk/net/Dm.h"
#include "sk/net/Kit.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <deque>
#include <filesystem>
#include <fstream>
#include <limits>
#include <map>
#include <mutex>
#include <optional>
#include <sstream>

namespace shieldkin::dm
{
	namespace
	{
		namespace D = sk::net::dm;
		using Clock = std::chrono::steady_clock;

		constexpr const char* kIni = "Data/SKSE/Plugins/ShieldKin.ini";
		constexpr float       kPi = 3.14159265f;

		// Vanilla records (Skyrim.esm) the summon catalog knows by name; anything else is a hex base id.
		constexpr struct
		{
			const char*   name;
			std::uint32_t base;
		} kCatalog[] = {
			{ "bandit", 0x00039D01 },          // EncBandit02Melee1HNordM
			{ "bandit_archer", 0x00037C05 },   // EncBandit02MissileNordM
			{ "bandit_mage", 0x00039D3E },     // EncBandit02MagicNordM
			{ "bandit_boss", 0x0003DEF5 },     // EncBandit04Boss1HNordM
			{ "hunter", 0x00073FBF },          // EncHunterNordM
			{ "dragon", 0x000F8115 },          // EncDragon01FireNoScript (a level-1 fire dragon; no quest script on it)
		};
		constexpr RE::FormID kBanditFaction = 0x0001BCC0, kPlayerFaction = 0x00000DB1, kFollowerFaction = 0x0005C84E;
		constexpr RE::FormID kDefaultPortalFx = 0x000E2D45;  // FXSovngardePortal

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken

		bool        g_isDm = false;  // the server's word (it enforces the seat; this only tells the player)
		std::string g_seat;

		struct Entry
		{
			std::string kind, args;
		};
		std::map<std::uint32_t, Entry> g_journal;  // the active entries we've been told of, by journal id

		// Console work on actors/refs, a few per frame.
		std::deque<std::pair<RE::NiPointer<RE::TESObjectREFR>, std::string>>                g_cmds;
		std::vector<std::pair<RE::NiPointer<RE::TESObjectREFR>, Clock::time_point>>        g_deleteLater;

		// Kill / rise: the state wanted of a target (a NetId or a form id), kept until its actor is so (a replica may not be
		// placed yet) or the wait is over.
		struct Want
		{
			bool         dead{};
			Clock::time_point until;
			int          tries{};
			Clock::time_point last{};
		};
		std::map<std::uint32_t, Want> g_wants;

		struct Portal
		{
			D::Portal                        p;
			RE::NiPointer<RE::TESObjectREFR> fx[2];
		};
		std::map<std::uint32_t, Portal> g_portals;
		bool                            g_armed = true;
		Clock::time_point               g_portalUntil{};
		std::optional<std::pair<std::string, D::Endpoint>> g_portalA;  // "!dm portal": the first endpoint, waiting for the second
		bool                                               g_portalOneWay = false;

		struct Camp
		{
			D::Camp                                       c;
			std::size_t                                   next{};
			std::vector<RE::NiPointer<RE::TESObjectREFR>> refs;
		};
		std::map<std::uint32_t, Camp> g_camps;

		Clock::time_point g_tick{};
		std::uint32_t     g_reqs = 0;
		std::uint64_t     g_applied = 0, g_refused = 0;

		bool  Enabled() { return GetPrivateProfileIntA("DM", "Enabled", 0, kIni) != 0; }
		float IniF(const char* a_key, float a_default)
		{
			char b[64]{};
			GetPrivateProfileStringA("DM", a_key, "", b, sizeof b, kIni);
			return b[0] ? std::strtof(b, nullptr) : a_default;
		}
		std::string IniS(const char* a_key, const char* a_default)
		{
			char b[260]{};
			GetPrivateProfileStringA("DM", a_key, a_default, b, sizeof b, kIni);
			return b;
		}

		void Say(const std::string& a_msg)
		{
			logger::info("dm: {}", a_msg);
			RE::SendHUDMessage::ShowHUDMessage(a_msg.c_str());
		}

		void Send(const std::string& a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, D::kNs, a_name, a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		// A request id the server keeps in the ledger (a retry of one gets the same answer): unique across sessions.
		void Request(const std::string& a_kind, const std::string& a_args)
		{
			const auto unix = std::chrono::duration_cast<std::chrono::seconds>(std::chrono::system_clock::now().time_since_epoch()).count();
			const auto req = std::format("d{:x}-{}", unix, ++g_reqs);
			logger::info("dm: asking the server: {} {}", a_kind, a_args.substr(0, 200));
			Send("do", req + " " + a_kind + " " + a_args);
		}

		void Queue(RE::TESObjectREFR* a_ref, std::string a_cmd) { g_cmds.emplace_back(RE::NiPointer<RE::TESObjectREFR>(a_ref), std::move(a_cmd)); }

		bool InWorld(RE::PlayerCharacter* a_player)
		{
			auto* ui = RE::UI::GetSingleton();
			return a_player && a_player->Is3DLoaded() && ui && !ui->IsMenuOpen(RE::MainMenu::MENU_NAME) && !ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
		}

		std::uint32_t Space(RE::TESObjectREFR* a_ref) { return replica::SpaceOf(a_ref); }

		float Dist2D(const RE::NiPoint3& a, float x, float y) { return std::hypot(a.x - x, a.y - y); }

		// ---- targets -----------------------------------------------------------------------------

		// The actor a request names: a NetId (ours or a replica) or a world actor by the server's form id.
		RE::Actor* Resolve(std::uint32_t a_target)
		{
			if (servermade::Made(a_target)) {
				return spawns::Lookup(a_target);
			}
			return RE::TESForm::LookupByID<RE::Actor>(quests::ToLocal(a_target));
		}

		RE::Actor* Pointed()
		{
			auto* pick = RE::CrosshairPickData::GetSingleton();
			if (!pick) {
				return nullptr;
			}
			for (int d : { 1, 0, 2 }) {  // right wand, left wand, head
				if (auto a = pick->targetActor[d].get()) {
					if (auto* actor = a->As<RE::Actor>()) {
						return actor;
					}
				}
			}
			return nullptr;
		}

		std::optional<std::uint32_t> TargetOf(RE::Actor* a_actor)
		{
			if (!a_actor) {
				return std::nullopt;
			}
			if (const auto id = spawns::AnyNetId(a_actor)) {
				return id;
			}
			return quests::ToServer(a_actor->GetFormID());
		}

		// ---- summons -----------------------------------------------------------------------------

		void Enlist(RE::Actor* a_actor, bool a_ally)
		{
			Queue(a_actor, "RemoveFromAllFactions");
			if (a_ally) {
				Queue(a_actor, std::format("AddToFaction {:08X} 0", kPlayerFaction));
				Queue(a_actor, std::format("AddToFaction {:08X} 0", kFollowerFaction));
			} else {
				Queue(a_actor, std::format("AddToFaction {:08X} 0", kBanditFaction));
				if (IniF("EnemyAggro", 1.0f) != 0.0f) {
					Queue(a_actor, "StartCombat 00000014");
				}
			}
		}

		// The DM's game places the summoned actors (a ring round the spot) through the networked spawns, then binds each NetId to
		// the journal entry so the server can despawn them on undo and tell late joiners.
		void DoSummon(std::uint32_t a_jid, const D::Summon& a_s)
		{
			const auto n = std::clamp<std::uint32_t>(a_s.count, 1, 24);
			const float ring = n == 1 ? 0.0f : 110.0f + 18.0f * static_cast<float>(n);
			std::uint32_t made = 0;
			for (std::uint32_t k = 0; k < n; ++k) {
				const float a = a_s.yaw + 2.0f * kPi * static_cast<float>(k) / static_cast<float>(n);
				const RE::NiPoint3 pos{ a_s.x + std::sin(a) * ring, a_s.y + std::cos(a) * ring, a_s.z };
				std::uint32_t netId = 0;
				if (auto* actor = spawns::Create(a_s.base, pos, a_s.yaw, netId); actor && netId) {
					Enlist(actor, a_s.ally);
					Send("bind", std::format("{} {:08X}", a_jid, netId));
					logger::info("dm: summoned {:08X} (base {:08X}, {}) for entry #{}", netId, a_s.base, a_s.ally ? "ally" : "enemy", a_jid);
					++made;
				}
			}
			Say(std::format("{} {} {}", a_s.ally ? "Summoned" : "Summoned (hostile)", made, made == 1 ? "actor" : "actors"));
		}

		// ---- apply / revert ----------------------------------------------------------------------

		void Apply(const D::Order& a_o)
		{
			g_journal[a_o.jid] = { a_o.kind, a_o.args };
			++g_applied;
			const auto now = Clock::now();
			if (a_o.kind == "summon") {
				// (the other games get the actors from the spawn messages; a replay at join must not summon again)
				if (const auto s = D::ParseSummon(a_o.args); s && a_o.fresh && a_o.by == net::MyId()) {
					DoSummon(a_o.jid, *s);
				}
			} else if (a_o.kind == "kill" || a_o.kind == "rise") {
				const auto target = static_cast<std::uint32_t>(std::strtoul(a_o.args.c_str(), nullptr, 16));
				g_wants[target] = Want{ a_o.kind == "kill", now + std::chrono::seconds(90) };
			} else if (a_o.kind == "portal") {
				if (const auto p = D::ParsePortal(a_o.args)) {
					g_portals[a_o.jid] = Portal{ *p, {} };
				}
			} else if (a_o.kind == "camp") {
				if (auto c = D::ParseCamp(a_o.args)) {
					g_camps[a_o.jid] = Camp{ std::move(*c), 0, {} };
				}
			}
		}

		void Remove(RE::NiPointer<RE::TESObjectREFR>& a_ref)
		{
			if (a_ref && !a_ref->IsDeleted()) {
				a_ref->Disable();
				g_deleteLater.emplace_back(a_ref, Clock::now() + std::chrono::seconds(5));  // let queued engine work drain
			}
			a_ref.reset();
		}

		void Revert(const D::Order& a_o)
		{
			g_journal.erase(a_o.jid);
			const auto now = Clock::now();
			if (a_o.kind == "kill" || a_o.kind == "rise") {
				// taking a kill back raises the target; taking a rise back kills it again
				const auto target = static_cast<std::uint32_t>(std::strtoul(a_o.args.c_str(), nullptr, 16));
				g_wants[target] = Want{ a_o.kind == "rise", now + std::chrono::seconds(90) };
			} else if (a_o.kind == "portal") {
				if (auto it = g_portals.find(a_o.jid); it != g_portals.end()) {
					Remove(it->second.fx[0]);
					Remove(it->second.fx[1]);
					g_portals.erase(it);
				}
			} else if (a_o.kind == "camp") {
				if (auto it = g_camps.find(a_o.jid); it != g_camps.end()) {
					for (auto& r : it->second.refs) {
						Remove(r);
					}
					g_camps.erase(it);
				}
			}
			// (a summon's actors are despawned by the server for everyone, ours included: Spawns.cpp)
		}

		void Inbox()
		{
			std::deque<sk::net::ModEvent> in;
			{
				std::scoped_lock l(g_lock);
				in.swap(g_inbox);
				if (g_newRun.Take()) {
					newrun::Dropped("dm", g_journal.size() + g_wants.size() + g_portals.size() + g_camps.size());
					for (auto& [jid, pt] : g_portals) {
						Remove(pt.fx[0]), Remove(pt.fx[1]);  // (as Revert does)
					}
					for (auto& [jid, c] : g_camps) {
						for (auto& r : c.refs) {
							Remove(r);
						}
					}
					g_journal.clear(), g_wants.clear(), g_portals.clear(), g_camps.clear();
				}
			}
			for (auto& e : in) {
				if (e.name == "seat") {
					std::istringstream s(e.payload);
					int                you = 0;
					s >> g_seat >> you;
					g_isDm = you != 0;
					logger::info("dm: the DM seat is {}{}", g_seat, g_isDm ? " (ours)" : "");
				} else if (e.name == "ok") {
					logger::info("dm: accepted: {}", e.payload);
				} else if (e.name == "denied") {
					++g_refused;
					Say("DM: refused (" + e.payload + ")");
				} else if (e.name == "apply" || e.name == "revert") {
					if (const auto o = D::ParseOrder(e.payload, e.name == "apply")) {
						logger::info("dm: {} {} {}{}", e.name, o->jid, o->kind, e.name == "apply" && !o->fresh ? " (replay)" : "");
						e.name == "apply" ? Apply(*o) : Revert(*o);
					} else {
						unresolved::Payload(e.name == "apply" ? "dm apply" : "dm revert", e.payload);
					}
				}
			}
		}

		// ---- the world's side of it -------------------------------------------------------------

		void Wants(const Clock::time_point& a_now)
		{
			for (auto it = g_wants.begin(); it != g_wants.end();) {
				auto&      w = it->second;
				RE::Actor* a = Resolve(it->first);
				bool       done = a_now > w.until;
				if (a && a->Is3DLoaded()) {
					if (w.dead && !a->IsDead()) {
						a->KillImmediate();
					} else if (!w.dead && a->IsDead()) {
						if (a_now - w.last > std::chrono::seconds(2) && w.tries < 5) {
							npcs::HoldAcrossSwap(a, "resurrected");  // (r1034)
							replica::RunOn(a, "Resurrect 0");
							w.last = a_now;
							++w.tries;
						}
					} else {
						done = true;
						logger::info("dm: {:08X} is {}", it->first, w.dead ? "dead" : "alive");
					}
				}
				it = done ? g_wants.erase(it) : std::next(it);
			}
		}

		std::optional<float> GroundAt(float a_x, float a_y, float a_zNear)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player ? player->GetParentCell() : nullptr;
			auto* world = cell ? cell->GetbhkWorld() : nullptr;
			if (!world) {
				return std::nullopt;
			}
			RE::CFilter f{};
			player->GetCollisionFilterInfo(f);
			RE::bhkPickData pick;
			const float     s = RE::bhkWorld::GetWorldScale(), top = a_zNear + 250.0f, len = 3000.0f;
			pick.rayInput.from = RE::hkVector4(a_x * s, a_y * s, top * s, 0.0f);
			pick.rayInput.to = RE::hkVector4(a_x * s, a_y * s, (top - len) * s, 0.0f);
			pick.rayInput.filterInfo.filter = (f.filter & 0xFFFF0000u) | static_cast<std::uint32_t>(RE::COL_LAYER::kLOS);
			{
				RE::BSReadLockGuard lock(world->worldLock);
				world->PickObject(pick);
			}
			if (!pick.rayOutput.HasHit()) {
				return std::nullopt;
			}
			return top - pick.rayOutput.hitFraction * len;
		}

		RE::NiPointer<RE::TESObjectREFR> PlaceStatic(std::uint32_t a_base, float a_x, float a_y, float a_z, float a_yaw)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(a_base);
			if (!player || !base) {
				logger::warn("dm: no base object {:08X} in this game", a_base);
				return {};
			}
			auto ref = player->PlaceObjectAtMe(base, false);
			if (!ref) {
				return {};
			}
			ref->SetPosition(RE::NiPoint3{ a_x, a_y, a_z });
			ref->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, a_yaw });
			return ref;
		}

		void Camps(RE::PlayerCharacter* a_player)
		{
			const auto me = a_player->GetPosition();
			for (auto& [jid, c] : g_camps) {
				if (c.next >= c.c.pieces.size() || Space(a_player) != c.c.space || Dist2D(me, c.c.x, c.c.y) > 4500.0f) {
					continue;  // built once we are there (the cell it stands in is loaded)
				}
				for (int n = 0; n < 8 && c.next < c.c.pieces.size(); ++n, ++c.next) {
					const auto& p = c.c.pieces[c.next];
					if (auto ref = PlaceStatic(p.base, p.x, p.y, p.z, p.yaw)) {
						c.refs.push_back(ref);
					}
				}
				if (c.next >= c.c.pieces.size()) {
					// (a sum of the pieces' places, whole units: every game should read the same)
					long sum = 0;
					for (auto& r : c.refs) {
						const auto p = r->GetPosition();
						sum += std::lround(p.x) + std::lround(p.y) + std::lround(p.z);
					}
					logger::info("dm: camp '{}' (#{}) built: {} of {} pieces, places sum {}", c.c.kit, jid, c.refs.size(), c.c.pieces.size(), sum);
				}
			}
		}

		void Teleport(RE::PlayerCharacter* a_player, const D::Endpoint& a_to, RE::TESObjectREFR* a_marker)
		{
			auto queue = [](std::string a_native, std::uint32_t a_target, std::vector<sk::net::CmdArg> a_args) {
				sk::net::EngineCmd c;
				c.native = std::move(a_native), c.target = a_target, c.args = std::move(a_args);
				quests::OnCommand(std::move(c));
			};
			auto form = [](std::uint32_t v) { sk::net::CmdArg a; a.kind = sk::net::CmdArg::Kind::kForm, a.form = v; return a; };
			auto num = [](float v) { sk::net::CmdArg a; a.kind = sk::net::CmdArg::Kind::kFloat, a.f = v; return a; };
			auto flag = [](bool v) { sk::net::CmdArg a; a.kind = sk::net::CmdArg::Kind::kBool, a.i = v; return a; };
			if (a_marker && !a_marker->IsDeleted()) {
				// (the engine loads the marker's cell if we're going to another, as it does for a load door)
				queue("ObjectReference.MoveTo", 0x14, { form(a_marker->GetFormID()), num(0.0f), num(0.0f), num(10.0f), flag(false) });
			} else if (a_to.space == Space(a_player)) {
				queue("ObjectReference.SetPosition", 0x14, { num(a_to.x), num(a_to.y), num(a_to.z + 10.0f) });
			} else {
				Say("This portal's other end isn't known to this game yet");
				return;
			}
			logger::info("dm: portal: to ({:.0f},{:.0f},{:.0f}) in {:X}", a_to.x, a_to.y, a_to.z, a_to.space);
		}

		void Portals(RE::PlayerCharacter* a_player, const Clock::time_point& a_now)
		{
			const auto  me = a_player->GetPosition();
			const auto  space = Space(a_player);
			const float radius = IniF("PortalRadius", 110.0f);
			const auto  fxBase = static_cast<std::uint32_t>(std::strtoul(IniS("PortalFx", "").c_str(), nullptr, 16));
			bool        closeBy = false;
			for (auto& [jid, pt] : g_portals) {
				const D::Endpoint* ends[2] = { &pt.p.a, &pt.p.b };
				for (int i = 0; i < 2; ++i) {
					const auto& e = *ends[i];
					if (e.space != space) {
						continue;
					}
					const float d = Dist2D(me, e.x, e.y);
					if (!pt.fx[i] && d < 5000.0f) {  // the cell is loaded: stand the portal's effect there
						pt.fx[i] = PlaceStatic(fxBase ? fxBase : kDefaultPortalFx, e.x, e.y, e.z, 0.0f);
					}
					if (d < radius * 1.4f && std::fabs(me.z - e.z) < 250.0f) {
						closeBy = true;
					}
					if (i == 1 && pt.p.oneWay) {
						continue;  // a one-way portal is entered at A only
					}
					if (g_armed && a_now >= g_portalUntil && d < radius && std::fabs(me.z - e.z) < 250.0f) {
						Teleport(a_player, *ends[1 - i], pt.fx[1 - i].get());
						g_armed = false;
						g_portalUntil = a_now + std::chrono::seconds(3);
						return;
					}
				}
			}
			if (!g_armed && !closeBy && a_now >= g_portalUntil) {
				g_armed = true;  // stepped away from every endpoint: a portal can be used again
			}
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		g_newRun.Set();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != D::kNs || a_event.sender != 0) {  // (only the server speaks in this namespace)
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Update()
	{
		const auto now = Clock::now();
		for (int n = 0; n < 40 && !g_cmds.empty(); ++n) {
			auto [ref, cmd] = std::move(g_cmds.front());
			g_cmds.pop_front();
			if (ref && !ref->IsDeleted()) {
				replica::RunOn(ref.get(), cmd);
			}
		}
		std::erase_if(g_deleteLater, [&](auto& p) {
			if (now < p.second) {
				return false;
			}
			if (p.first && !p.first->IsDeleted()) {
				p.first->SetDelete(true);
			}
			return true;
		});
		if (!net::Enabled() || !Enabled()) {
			return;
		}
		Inbox();
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (net::MyId() == 0 || !InWorld(player)) {
			return;
		}
		if (now - g_tick < std::chrono::milliseconds(150)) {
			return;
		}
		g_tick = now;
		Wants(now);
		Camps(player);
		Portals(player, now);
	}

	// ---- the dev command and the voice seam ----------------------------------------------------

	namespace
	{
		std::uint32_t BaseOf(const std::string& a_name)
		{
			for (auto& c : kCatalog) {
				if (a_name == c.name) {
					return c.base;
				}
			}
			return static_cast<std::uint32_t>(std::strtoul(a_name.c_str(), nullptr, 16));
		}

		D::Endpoint Here(RE::PlayerCharacter* a_player)
		{
			const auto p = a_player->GetPosition();
			return { Space(a_player), p.x, p.y, p.z };
		}

		void DoTarget(const char* a_kind, const std::string& a_arg)
		{
			std::optional<std::uint32_t> t;
			if (!a_arg.empty()) {
				t = static_cast<std::uint32_t>(std::strtoul(a_arg.c_str(), nullptr, 16));
			} else {
				t = TargetOf(Pointed());
			}
			if (!t || *t == 0) {
				Say("Point at someone, or give a target");
				return;
			}
			Request(a_kind, std::format("{:08X}", *t));
		}

		void DoSummonCmd(RE::PlayerCharacter* a_player, bool a_ally, const std::string& a_name, int a_count)
		{
			const auto base = BaseOf(a_name);
			if (!base) {
				Say("Summon what? " + a_name);
				return;
			}
			const float        h = a_player->GetAngleZ();
			const RE::NiPoint3 at = a_player->GetPosition() + RE::NiPoint3{ std::sin(h), std::cos(h), 0.0f } * 450.0f;
			D::Summon          s{ a_ally, base, static_cast<std::uint32_t>(std::clamp(a_count, 1, 24)), Space(a_player), at.x, at.y, at.z, a_ally ? h : h + kPi };
			Request("summon", D::Format(s));
		}

		void DoPortal(RE::PlayerCharacter* a_player, const std::string& a_name, bool a_oneWay)
		{
			if (a_name == "cancel") {
				g_portalA.reset();
				Say("Portal cancelled");
				return;
			}
			if (!g_portalA) {
				g_portalA = std::pair{ a_name.empty() ? std::format("portal{}", g_portals.size() + 1) : a_name, Here(a_player) };
				g_portalOneWay = a_oneWay;
				Say("Portal: end A is here. Go to the other place and say it again.");
				return;
			}
			D::Portal p{ g_portalA->first, g_portalOneWay, g_portalA->second, Here(a_player) };
			g_portalA.reset();
			Request("portal", D::Format(p));
		}

		std::optional<sk::net::kit::Kit> LoadKit(const std::string& a_name)
		{
			if (a_name.empty() || a_name.find_first_of("/\\.") != std::string::npos) {
				return std::nullopt;
			}
			const auto    dir = IniS("KitDir", "Data/SKSE/Plugins/ShieldKin/kits");
			std::ifstream f(std::filesystem::path(dir) / (a_name + ".json"));
			if (!f) {
				logger::warn("dm: no kit '{}' in {}", a_name, dir);
				return std::nullopt;
			}
			std::stringstream ss;
			ss << f.rdbuf();
			std::string err;
			auto        kit = sk::net::kit::ParseKit(ss.str(), &err);
			if (!kit) {
				logger::warn("dm: kit '{}' is not valid: {}", a_name, err);
			}
			return kit;
		}

		void DoCamp(RE::PlayerCharacter* a_player, const std::string& a_kit, bool a_force)
		{
			auto kit = LoadKit(a_kit);
			if (!kit) {
				Say("No kit called " + a_kit);
				return;
			}
			const float        h = a_player->GetAngleZ();
			const RE::NiPoint3 origin = a_player->GetPosition() + RE::NiPoint3{ std::sin(h), std::cos(h), 0.0f } * (kit->radius * 0.6f);
			// The site: ground height at the centre and round a ring; steeper than the kit allows is refused.
			const auto centre = GroundAt(origin.x, origin.y, origin.z);
			if (centre) {
				std::vector<std::pair<float, float>> ring;
				const float                          r = kit->radius * 0.6f;
				for (int k = 0; k < 8; ++k) {
					const float a = 2.0f * kPi * static_cast<float>(k) / 8.0f;
					const auto  g = GroundAt(origin.x + std::sin(a) * r, origin.y + std::cos(a) * r, *centre);
					ring.emplace_back(r, g ? *g : std::numeric_limits<float>::quiet_NaN());
				}
				const float slope = sk::net::kit::SlopeDegrees(ring, *centre);
				logger::info("dm: camp site slope {:.1f} degrees (the kit allows {:.0f})", slope, kit->maxSlope);
				if (slope > kit->maxSlope && !a_force) {
					Say(std::format("Too steep for a {} here ({:.0f} degrees); '!dm camp {} force' builds anyway", kit->name, slope, a_kit));
					return;
				}
			}
			D::Camp c{ a_kit, Space(a_player), origin.x, origin.y, centre ? *centre : origin.z, h, {} };
			int     floating = 0;
			for (auto& p : sk::net::kit::Layout(*kit, origin.x, origin.y, centre ? *centre : origin.z, h)) {
				float z = p.z + p.lift;  // not snapped: above the origin
				if (p.snap) {
					if (const auto g = GroundAt(p.x, p.y, centre ? *centre : origin.z)) {
						z = *g + p.lift;
					} else {
						++floating;
					}
				}
				c.pieces.push_back({ p.base, p.x, p.y, z, p.yaw });
			}
			if (floating) {
				logger::warn("dm: {} pieces found no ground under them and stand at the site's height", floating);
			}
			Request("camp", D::Format(c));
		}
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd != "!dm" && a_cmd.rfind("!dm ", 0) != 0) {
			return false;
		}
		if (!Enabled()) {
			logger::warn("dm: [DM] Enabled=0 in ShieldKin.ini");
			return true;
		}
		std::istringstream       in(a_cmd.size() > 4 ? a_cmd.substr(4) : "");
		std::vector<std::string> w;
		for (std::string t; in >> t;) {
			w.push_back(t);
		}
		const std::string verb = w.empty() ? "status" : w[0];
		const auto        arg = [&](std::size_t i) { return i < w.size() ? w[i] : std::string(); };
		auto*             player = RE::PlayerCharacter::GetSingleton();
		if (verb == "status" || verb == "list") {
			logger::info("dm: {}", Summary());
			for (auto& [jid, e] : g_journal) {
				logger::info("dm:   #{} {} {}", jid, e.kind, e.args.substr(0, 100));
			}
			return true;
		}
		if (verb == "where" && player) {  // dev: where we stand (portal endpoints, fixtures)
			const auto p = player->GetPosition();
			logger::info("dm: where space {:X} at ({:.1f},{:.1f},{:.1f}) heading {:.3f}", Space(player), p.x, p.y, p.z, player->GetAngleZ());
			return true;
		}
		if (verb == "look") {  // dev: "!dm look <target hex>": how this game has an actor (a NetId, or a form id)
			const auto id = static_cast<std::uint32_t>(std::strtoul(arg(1).c_str(), nullptr, 16));
			if (auto* a = Resolve(id)) {
				const auto p = a->GetPosition();
				logger::info("dm: look {:08X}: actor {:08X} at ({:.0f},{:.0f},{:.0f}) space {:X} 3d={} dead={}", id, a->GetFormID(), p.x, p.y, p.z, Space(a),
					a->Is3DLoaded() ? 1 : 0, a->IsDead() ? 1 : 0);
			} else {
				logger::info("dm: look {:08X}: no such actor here", id);
			}
			return true;
		}
		if (!player || net::MyId() == 0) {
			logger::warn("dm: not connected to a server");
			return true;
		}
		if (verb == "summon" && (arg(1) == "ally" || arg(1) == "enemy") && !arg(2).empty()) {
			DoSummonCmd(player, arg(1) == "ally", arg(2), arg(3).empty() ? 1 : std::atoi(arg(3).c_str()));
		} else if (verb == "kill" || verb == "rise") {
			DoTarget(verb.c_str(), arg(1));
		} else if (verb == "portal") {
			DoPortal(player, arg(1), arg(2) == "oneway" || arg(1) == "oneway");
		} else if (verb == "camp" && !arg(1).empty()) {
			DoCamp(player, arg(1), arg(2) == "force");
		} else if (verb == "undo") {
			Send("undo", arg(1));
		} else if (verb == "say") {
			OnPhrase(a_cmd.size() > 8 ? a_cmd.substr(8) : "");
		} else {
			logger::warn("dm: !dm summon <ally|enemy> <name|hex> [n] | kill|rise [target] | portal [name] | camp <kit> [force] | undo [id] | list | say <phrase>");
		}
		return true;
	}

	bool OnPhrase(const std::string& a_text)
	{
		std::string t;
		for (char c : a_text) {
			t.push_back(static_cast<char>(std::tolower(static_cast<unsigned char>(c))));
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!Enabled() || !player || net::MyId() == 0) {
			return false;
		}
		if (t == IniS("DieWord", "die")) {
			DoTarget("kill", "");
			return true;
		}
		if (t == IniS("RiseWord", "rise")) {
			DoTarget("rise", "");
			return true;
		}
		if (t.rfind("summon ", 0) == 0) {  // "summon three bandits" / "summon 3 enemy bandit"
			static const std::map<std::string, int> words = { { "a", 1 }, { "one", 1 }, { "two", 2 }, { "three", 3 }, { "four", 4 }, { "five", 5 }, { "six", 6 } };
			std::istringstream                      in(t.substr(7));
			std::string                             a, b;
			in >> a >> b;
			int count = words.contains(a) ? words.at(a) : std::atoi(a.c_str());
			if (b.size() > 1 && b.back() == 's') {
				b.pop_back();
			}
			if (count > 0 && BaseOf(b)) {
				DoSummonCmd(player, false, b, count);
				return true;
			}
		}
		return false;
	}

	std::string Summary()
	{
		return std::format("seat {}{}; {} active entries ({} applied, {} refused), {} portals, {} camps, {} kill/rise pending", g_seat.empty() ? "-" : g_seat,
			g_isDm ? " (ours)" : "", g_journal.size(), g_applied, g_refused, g_portals.size(), g_camps.size(), g_wants.size());
	}
}
