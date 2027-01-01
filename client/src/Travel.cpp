#include "Travel.h"

#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "PartyMapRules.h"
#include "Quests.h"
#include "StatePipe.h"
#include "TravelChoice.h"
#include "Unresolved.h"

#include <algorithm>
#include <chrono>
#include <iterator>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <deque>
#include <format>
#include <limits>
#include <map>
#include <tuple>
#include <mutex>
#include <optional>
#include <set>
#include <sstream>
#include <string>
#include <vector>

namespace shieldkin::travel
{
	namespace
	{
		using SClock = std::chrono::steady_clock;
		using namespace std::chrono_literals;

		constexpr const char* kNs = "shieldkin.travel";
		constexpr auto        kSeenEvery = 3s;
		constexpr auto        kMarkersEvery = 30s;
		// (kStopRange, kGain, kViaWalk, kWalkToStopGain: TravelChoice.h, with the rule they belong to)
		constexpr float       kArrived = 3000.0f;        // standing this near the destination: there
		constexpr float       kSlotRadius = 150.0f;      // the party is put this far apart round the destination

		// (the hold capitals the carriages go to, kCapitals: TravelChoice.h)
		const Capital* CapitalOf(std::uint32_t a_server)
		{
			for (const auto& c : kCapitals) {
				if (c.marker == a_server) {
					return &c;
				}
			}
			return nullptr;
		}

		// The worldspace trips are measured in, as the server's (travel.rs root_space): the five cities' own worldspaces (Whiterun, Riften,
		// Windhelm, Markarth, Solitude) share Tamriel's coordinates; every other keeps its own. Before 11-22 this followed parentWorld, and
		// Fort Dawnguard's 02001DB8 (its parent Tamriel, its coordinates its own) became Tamriel: a goal in it matched no marker and the
		// player was never "here", so every game answered "no trip helps" with the walk and the nearest marker infinite (batch-1122-1044).
		RE::TESWorldSpace* Root(RE::TESWorldSpace* a_ws)
		{
			static constexpr RE::FormID kCities[] = { 0x1A26F, 0x16BB4, 0x1691D, 0x16D71, 0x37EDF };
			if (a_ws && std::find(std::begin(kCities), std::end(kCities), a_ws->GetFormID()) != std::end(kCities)) {
				if (auto* tamriel = RE::TESForm::LookupByID<RE::TESWorldSpace>(0x3C)) {
					return tamriel;
				}
			}
			return a_ws;
		}

		struct Marker
		{
			RE::FormID    local{};
			std::uint32_t server{};
			int           flags{};  // 1 shown, 2 can travel to
			std::string   name;
			RE::NiPoint3  pos;
			RE::FormID    world{};  // local
		};

		struct Go
		{
			std::uint64_t tid{};
			std::string   via;
			RE::FormID    dest{};  // local
			float         x{}, y{}, z{};
			bool          replay{};
			// (round 145) where the server sets our player down (`land=`, landspot.rs), when it named a spot for our id
			std::optional<RE::NiPoint3> land;
		};

		std::mutex          g_lock;
		std::deque<Go>      g_inbox;
		std::deque<std::string> g_denies;
		newrun::Owed        g_newRun;  // (under g_lock; r1097)
		std::optional<std::tuple<RE::FormID, float, float>> g_want;
		std::optional<RE::FormID> g_hired;  // a carriage hired by talk: its destination (local id), from the VM thread
		std::optional<RE::FormID> g_pick;   // the gym's map pick (`!gym mappick`): the marker (local id), from the network thread
		struct RaceAt { bool hire; RE::FormID id; std::int64_t at; };  // the gym's act at a shared moment: an ask (`!gym travelask`) or a hire (`!gym hire`)
		std::optional<RaceAt> g_race;  // (local ids; unix ms)

		// game thread
		SClock::time_point          g_nextSeen{}, g_nextMarkers{};
		std::string                 g_lastMarkers;
		std::set<std::uint64_t>     g_done;  // trips carried out (or found done) this session
		std::optional<Go>           g_trip;  // the trip being carried out
		enum class Step { kWaitFree, kFading, kMoving, kSettling } g_step{ Step::kWaitFree };
		SClock::time_point          g_stepAt{}, g_tripAt{};
		int                         g_moves = 0;
		std::uint64_t               g_reqs = 0;
		partymap::Refused           g_refused;    // (r1093, TripsFromParty) markers the server said it does not know
		std::string                 g_askedReq;   // ... and our last planned map ask, which such a refusal answers
		std::string                 g_state = "idle", g_why;
		std::uint64_t               g_tid = 0;
		std::optional<RE::NiPoint3> g_walkTo;
		std::uint32_t               g_walkToWorld{};  // (round 477) the walk-to's worldspace (server id): the frame the stop was chosen in
		std::optional<RE::FormID>   g_picking;  // the gym's map pick being carried out: the map opened, waiting to confirm
		SClock::time_point          g_pickAt{};
		bool                        g_mapHooked = false;
		std::optional<RaceAt> g_raceDue;  // (game thread) the act waiting for its moment
		std::string                 g_json = "null";  // (the eyes read it on their own thread: a copy under g_lock)

		bool On() { return gates::Get().partyTravel && net::Enabled(); }

		void Send(const char* a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		sk::net::CmdArg Bool(bool a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kBool, a.i = a_v;
			return a;
		}
		sk::net::CmdArg Float(float a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kFloat, a.f = a_v;
			return a;
		}
		sk::net::CmdArg Form(std::uint32_t a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kForm, a.form = a_v;
			return a;
		}
		void Queue(std::string a_native, std::uint32_t a_target, std::vector<sk::net::CmdArg> a_args)
		{
			sk::net::EngineCmd c;
			c.native = std::move(a_native), c.target = a_target, c.args = std::move(a_args);
			quests::OnCommand(std::move(c));
		}
		void Fade(bool a_out)
		{
			Queue(a_out && REL::Module::IsVR() ? "Game.FadeOutGameRemain" : "Game.FadeOutGame", 0, { Bool(a_out), Bool(true), Float(0.0f), Float(0.5f) });
		}
		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		bool Loading()
		{
			auto* ui = RE::UI::GetSingleton();
			return !ui || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
		}

		bool Free(RE::PlayerCharacter* a_p)
		{
			auto* ui = RE::UI::GetSingleton();
			return a_p && ui && !a_p->IsDead() && !ui->GameIsPaused() && !ui->IsMenuOpen(RE::DialogueMenu::MENU_NAME) && !ui->IsMenuOpen(RE::ContainerMenu::MENU_NAME) &&
			       !ui->IsMenuOpen(RE::BarterMenu::MENU_NAME);
		}

		std::uint32_t Server(RE::FormID a_local)
		{
			const auto s = quests::ToServer(a_local);
			return s ? s : a_local;
		}

		std::vector<Marker> Markers(RE::PlayerCharacter* a_p)
		{
			std::vector<Marker> out;
			const auto&         list = REL::Module::IsVR() ? a_p->GetVRPlayerRuntimeData()->currentMapMarkers : a_p->GetPlayerRuntimeData().currentMapMarkers;
			for (const auto& h : list) {
				auto ref = h.get();
				if (!ref) {
					continue;
				}
				const auto* x = ref->extraList.GetByType<RE::ExtraMapMarker>();
				if (!x || !x->mapData) {
					continue;
				}
				Marker m;
				m.flags = (x->mapData->flags.any(RE::MapMarkerData::Flag::kVisible) ? 1 : 0) | (x->mapData->flags.any(RE::MapMarkerData::Flag::kCanTravelTo) ? 2 : 0);
				if (!m.flags) {
					continue;
				}
				m.local = ref->GetFormID();
				m.server = Server(m.local);
				const char* n = x->mapData->locationName.fullName.c_str();  // (the member: TESFullName::GetFullName is not exported to the plugin, lld-link)
				m.name = n ? n : "";
				m.pos = ref->GetPosition();
				auto* ws = Root(ref->GetWorldspace());
				m.world = ws ? ws->GetFormID() : 0;
				out.push_back(std::move(m));
			}
			return out;
		}

		float Dist2(float a_x, float a_y, float b_x, float b_y) { return std::sqrt((a_x - b_x) * (a_x - b_x) + (a_y - b_y) * (a_y - b_y)); }

		void SendSeen(RE::PlayerCharacter* a_p, SClock::time_point a_now)
		{
			auto*         cell = a_p->GetParentCell();
			const bool    interior = cell && cell->IsInteriorCell();
			auto*         ws = Root(a_p->GetWorldspace());
			std::string   mk;
			{
				std::map<std::uint32_t, int> shown;
				for (const auto& m : Markers(a_p)) {
					if (statepipe::OldRunMark(m.server)) {
						continue;  // (r1093, MarksNewRun: the last server's party's, not this save's: a new campaign is never seeded with it)
					}
					shown[m.server] = m.flags;
				}
				for (const auto& [r, f] : shown) {
					mk += std::format("{}{:X}:{}", mk.empty() ? "" : ",", r, f);
				}
				if (mk.empty()) {
					mk = "-";
				}
			}
			std::string send = "=";
			if (mk != g_lastMarkers || a_now >= g_nextMarkers) {
				send = mk;
				g_lastMarkers = mk;
				g_nextMarkers = a_now + kMarkersEvery;
			}
			// (the player's SpeedMult and scale: the engine's fast travel speed is the walk speed x scale x SpeedMult / 100, travel.rs hours_for)
			const float sm = a_p->AsActorValueOwner()->GetActorValue(RE::ActorValue::kSpeedMult);
			const float sc = a_p->GetScale();
			Send("seen", std::format("{} {:X} {:X} {:.0f} {:.0f} {} {:.1f} {:.3f}", a_p->IsInCombat() ? 1 : 0, interior || !ws ? 0u : Server(ws->GetFormID()), interior && cell ? Server(cell->GetFormID()) : 0u,
							 a_p->GetPositionX(), a_p->GetPositionY(), send, sm, sc));
		}

		// The pilot's wish: choose the trip (or a walk to a carriage stop, or nothing) and propose it. The game names only ids; the server
		// holds where each is (travel.rs Places, CAPITALS) and refuses an id it does not know.
		void Choose(RE::PlayerCharacter* a_p, RE::FormID a_world, float a_gx, float a_gy)
		{
			g_walkTo.reset();
			if (auto* gw = Root(RE::TESForm::LookupByID<RE::TESWorldSpace>(a_world))) {
				a_world = gw->GetFormID();  // (a goal in a city's worldspace: Tamriel's frame, as the markers and the player)
			}
			// the objective, for the server's straggler rule (travel.rs `sets_back`: no trip that takes a mate already near it farther away)
			const std::string goal = std::format(" g={:X},{:.0f},{:.0f}", Server(a_world), a_gx, a_gy);
			auto*       cell = a_p->GetParentCell();
			const bool  interior = cell && cell->IsInteriorCell();
			auto*       ws = Root(a_p->GetWorldspace());
			const bool  here = !interior && ws && ws->GetFormID() == a_world;
			const auto  ms = Markers(a_p);
			// which trip: client/src/TravelChoice.h (pure; client/test/travel_choice_test.cpp). Here only the game's facts go in and
			// its answer goes out.
			choice::Input in;
			in.px = a_p->GetPositionX(), in.py = a_p->GetPositionY();
			in.here = here, in.tamriel = a_world == 0x3C;
			in.gx = a_gx, in.gy = a_gy;
			in.viaFarOnly = gates::Get().viaFarOnly;
			in.markers.reserve(ms.size());
			for (const auto& m : ms) {  // (one for one with ms: the answer's `map` is an index into both)
				in.markers.push_back({ m.server, m.pos.x, m.pos.y, (m.flags & 2) != 0, m.world == a_world });
			}
			// (r1093) the server names the markers a trip can go to; what else this game's map shows is no place to plan for
			const double now = std::chrono::duration<double>(SClock::now().time_since_epoch()).count();
			if (const int off = partymap::OnlyTheServers(in.markers, gates::Get().tripsFromParty, g_refused, now,
					[](std::uint32_t a_id) { return statepipe::LedgerValue(sk::net::state::Cls::kMark, a_id) == 1; })) {
				logger::info("travel: {} marker(s) on our map are not the party's by the server: no trip is planned to them", off);
			}
			const choice::Choice c = choice::Choose(in);
			const float          cur = c.cur, rMap = c.rMap, rCart = c.rCart, rVia = c.rVia, stopD = c.stopD;
			switch (c.kind) {
			case choice::Kind::Via: {
				const std::string req = std::format("p{}-{}", net::MyId(), ++g_reqs);
				g_askedReq = req;
				Send("ask", std::format("{} map {:X}{} via={:X}", req, c.from->marker, goal, c.to->marker));  // (round 276: the ride's capital, for the server's setback rule)
				g_state = "asked", g_why = std::format("map to the carriage city {:08X}, then a carriage {:.0f} from the goal (walk {:.0f})", c.from->marker, rVia, cur);
				break;
			}
			case choice::Kind::Map: {
				const Marker&     best = ms[static_cast<std::size_t>(c.map)];
				const std::string req = std::format("p{}-{}", net::MyId(), ++g_reqs);
				g_askedReq = req;
				Send("ask", std::format("{} map {:X}{}", req, best.server, goal));
				g_state = "asked", g_why = std::format("map to {} ({:08X}), {:.0f} from the goal (walk {:.0f})", best.name, best.local, rMap, cur);
				break;
			}
			case choice::Kind::Cart: {
				const std::string req = std::format("p{}-{}", net::MyId(), ++g_reqs);
				Send("ask", std::format("{} cart {:X} {:X}{}", req, c.to->marker, c.from->marker, goal));
				g_state = "asked", g_why = std::format("carriage from {:08X} to {:08X}, {:.0f} from the goal (walk {:.0f})", c.from->marker, c.to->marker, rCart, cur);
				break;
			}
			case choice::Kind::WalkToStop:
				g_walkTo = RE::NiPoint3{ c.from->x, c.from->y, c.from->z };
				// (round 477: the stop is in the frame it was chosen in (WalkToStop needs in.tamriel: Tamriel's), never the city's own
				// worldspace the player may stand in; the pilot goes there by the door table when that is not its own world)
				g_walkToWorld = Server(a_world);
				g_state = "walkto", g_why = std::format("walk to the carriage stop of {:08X} ({:.0f} away), then ride to {:08X} ({:.0f} from the goal; walk {:.0f})", c.from->marker, stopD, c.to->marker, rCart, cur);
				break;
			default:
				g_state = "none", g_why = std::format("no trip helps (nearest discovered marker {:.0f} from the goal; walk {:.0f}; {} markers)", rMap, cur, ms.size());
				break;
			}
			logger::info("travel: wish ({:.0f},{:.0f}) in {:08X}: {} {}", a_gx, a_gy, a_world, g_state, g_why);
		}

		void Start(const Go& a_go, RE::PlayerCharacter* a_p)
		{
			if (g_done.contains(a_go.tid)) {
				Send("done", std::to_string(a_go.tid));
				return;
			}
			auto* ws = Root(a_p->GetWorldspace());
			auto* dest = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_go.dest);
			auto* dws = dest ? Root(dest->GetWorldspace()) : nullptr;
			if (a_go.replay && ws && dws == ws && Dist2(a_p->GetPositionX(), a_p->GetPositionY(), a_go.x, a_go.y) < kArrived) {
				g_done.insert(a_go.tid);
				Send("done", std::to_string(a_go.tid));
				logger::info("travel: trip {} (a replay) found done: we stand at the destination", a_go.tid);
				return;
			}
			g_trip = a_go, g_step = Step::kWaitFree, g_stepAt = g_tripAt = SClock::now(), g_moves = 0;
			g_state = "travelling", g_tid = a_go.tid, g_why = std::format("{} to {:08X}{}", a_go.via, a_go.dest, a_go.replay ? " (replay)" : "");
			logger::info("travel: trip {}: {}", a_go.tid, g_why);
		}

		void Carry(RE::PlayerCharacter* a_p, SClock::time_point a_now)
		{
			if (!g_trip) {
				return;
			}
			auto& t = *g_trip;
			if (g_step == Step::kWaitFree) {
				if (Free(a_p) || a_now - g_stepAt > 60s) {
					Hud(t.via == "cart" ? "The party takes the carriage..." : "The party travels...");
					Fade(true);
					g_step = Step::kFading, g_stepAt = a_now;
				}
			} else if (g_step == Step::kFading && a_now - g_stepAt >= 600ms) {
				const double a = (net::MyId() % 6) * (3.14159265 / 3.0);
				float        ox = kSlotRadius * static_cast<float>(std::cos(a)), oy = kSlotRadius * static_cast<float>(std::sin(a)), oz = 20.0f;
				if (t.land && gates::Get().partyLand) {
					// (round 145) the server's spot, as an offset from the marker it names (the same data's place on both sides: MoveTo
					// to the marker keeps its worldspace or cell, then the offset), a little above the ground it checked
					ox = t.land->x - t.x, oy = t.land->y - t.y, oz = t.land->z - t.z + 20.0f;
					if (g_moves == 0) {
						logger::info("travel: trip {}: landing at the server's spot ({:.0f},{:.0f},{:.0f}), {:.0f} from the marker", t.tid, t.land->x, t.land->y, t.land->z, Dist2(t.land->x, t.land->y, t.x, t.y));
					}
				}
				Queue("ObjectReference.MoveTo", 0x14, { Form(t.dest), Float(ox), Float(oy), Float(oz), Bool(false) });
				++g_moves;
				g_step = Step::kMoving, g_stepAt = a_now;
			} else if (g_step == Step::kMoving || g_step == Step::kSettling) {
				const float tx = t.land && gates::Get().partyLand ? t.land->x : t.x, ty = t.land && gates::Get().partyLand ? t.land->y : t.y;
				const bool there = !Loading() && a_p->Is3DLoaded() && Dist2(a_p->GetPositionX(), a_p->GetPositionY(), tx, ty) < kArrived;
				if (there && g_step == Step::kMoving) {
					g_step = Step::kSettling, g_stepAt = a_now;
				} else if (there && a_now - g_stepAt >= 1500ms) {
					Fade(false);
					g_done.insert(t.tid);
					Send("done", std::to_string(t.tid));
					logger::info("travel: trip {} done: at ({:.0f},{:.0f}) after {:.1f} s", t.tid, a_p->GetPositionX(), a_p->GetPositionY(), std::chrono::duration<double>(a_now - g_tripAt).count());
					g_state = "arrived", g_trip.reset();
				} else if (!there && !Loading() && a_now - g_stepAt > 20s) {
					if (g_moves < 2) {
						logger::info("travel: trip {}: not at the destination 20 s after the move; moving again", t.tid);
						g_step = Step::kFading, g_stepAt = a_now - 600ms;
					} else {
						Fade(false);
						logger::info("travel: trip {} FAILED: not at the destination after two moves (the server sends it again when we come back)", t.tid);
						g_state = "failed", g_trip.reset();
					}
				}
			}
		}

		// ---- a human's map pick (docs/design/party-travel.md "The map pick") ----
		// SkyrimVR 1.4.15: the map menu's "Fast travel to X?" box answers through FastTravelConfirmCallback (anonymous namespace, RTTI
		// .?AVFastTravelConfirmCallback@?A0xa3b1ce23@@), vtable +0x174AE18, slot 1 Run(this, button) = +0x91A4E0. Its Yes (button 1) reads the
		// MapMenu (this +0x10) and its picked marker (MapMenu +0xA8, ObjectRefHandle: CommonLib's VR mapMarker) and queues
		// FadeThenFastTravelCallback, which closes the map; the player's fast travel (0x1406BE070) then runs. Any other button is the No path
		// (the map stays, its controls come back). With the gate on, Yes on a marker becomes the party's `ask map <marker>` and the engine is
		// given No; the map is then closed, and the party moves on the server's `go` like any trip.
		constexpr std::uintptr_t kConfirmVtblRva = 0x174AE18;
		constexpr std::uintptr_t kConfirmRunRva = 0x91A4E0;
		constexpr std::uint8_t   kConfirmRunHead[] = { 0x40, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x30, 0x48, 0xC7, 0x44, 0x24, 0x20, 0xFE, 0xFF, 0xFF };
		constexpr std::size_t    kMenuOfCallback = 0x10, kMarkerOfMenu = 0xA8;
		constexpr std::uint8_t   kYes = 1, kNo = 2;

		using ConfirmRun_t = void (*)(void*, std::uint8_t);
		ConfirmRun_t  g_confirmRun = nullptr;
		std::uint64_t g_mapAsks = 0;

		// (the game thread: the UI answers its message boxes there)
		bool AskForPick(RE::TESObjectREFR* a_marker, const char* a_how)
		{
			const auto* x = a_marker ? a_marker->extraList.GetByType<RE::ExtraMapMarker>() : nullptr;
			if (!x || !x->mapData) {
				logger::info("travel: map pick ({}): {:08X} is not a map marker; the engine's own fast travel runs", a_how, a_marker ? a_marker->GetFormID() : 0);
				return false;
			}
			if (g_trip) {
				Hud("The party is already travelling");
				return true;
			}
			const char* n = x->mapData->locationName.fullName.c_str();
			Send("ask", std::format("m{}-{} map {:X}", net::MyId(), ++g_reqs, Server(a_marker->GetFormID())));
			++g_mapAsks;
			g_state = "asked", g_why = std::format("map pick ({}): {} ({:08X})", a_how, n ? n : "", a_marker->GetFormID());
			logger::info("travel: {}", g_why);
			return true;
		}

		void ConfirmThunk(void* a_cb, std::uint8_t a_button)
		{
			if (a_button == kYes && On() && net::MyId() && a_cb) {
				auto* menu = *reinterpret_cast<std::uint8_t**>(static_cast<std::uint8_t*>(a_cb) + kMenuOfCallback);
				RE::NiPointer<RE::TESObjectREFR> ref;
				if (menu) {
					ref = reinterpret_cast<RE::ObjectRefHandle*>(menu + kMarkerOfMenu)->get();
				}
				if (ref && AskForPick(ref.get(), "the map")) {
					g_confirmRun(a_cb, kNo);  // (the engine's own No: the menu's state is put back as when a player declines)
					if (auto* q = RE::UIMessageQueue::GetSingleton()) {
						q->AddMessage(RE::MapMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
					}
					return;
				}
			}
			g_confirmRun(a_cb, a_button);
		}

		// The gym's click: the engine's callback object (its vtable, its menu) run through the vtable's (hooked) slot with Yes.
		void ConfirmViaVtable(RE::IMenu* a_menu)
		{
			alignas(16) std::uint8_t cb[0x40]{};
			const auto               vt = REL::Module::get().base() + kConfirmVtblRva;
			*reinterpret_cast<std::uintptr_t*>(cb) = vt;
			*reinterpret_cast<RE::IMenu**>(cb + kMenuOfCallback) = a_menu;
			reinterpret_cast<ConfirmRun_t>(*reinterpret_cast<const std::uintptr_t*>(vt + sizeof(void*)))(cb, kYes);
		}

		// The confirm itself, on the UI thread with the map open (a UI task queued by OnMapOpened: the map pauses the game, so the per-frame
		// Update does not run while it is up; batch-1121-1508's travel-map-pick waited for it there, and the pilot closed the map first).
		void ConfirmPick()
		{
			if (!g_picking) {
				return;
			}
			auto* ui = RE::UI::GetSingleton();
			auto* marker = RE::TESForm::LookupByID<RE::TESObjectREFR>(*g_picking);
			auto  menu = ui ? ui->GetMenu(RE::MapMenu::MENU_NAME) : RE::GPtr<RE::IMenu>{};
			if (!marker || !g_mapHooked || !menu) {
				logger::info("travel: map pick (gym) {:08X}: {}", *g_picking, !marker ? "no such marker" : !g_mapHooked ? "the map is not hooked" : "the map is not open");
				g_picking.reset();
				return;
			}
			*reinterpret_cast<RE::ObjectRefHandle*>(reinterpret_cast<std::uint8_t*>(menu.get()) + kMarkerOfMenu) = marker->CreateRefHandle();
			const auto before = g_mapAsks;
			ConfirmViaVtable(menu.get());
			logger::info("travel: map pick (gym) {:08X}: the confirm ran through the hooked vtable; {}", *g_picking, g_mapAsks > before ? "it asked the server" : "it did NOT ask");
			g_picking.reset();
		}

		// (the game thread, when it runs: a pick whose map never opened gives up)
		void Picking(SClock::time_point a_now)
		{
			if (g_picking && a_now - g_pickAt > 20s) {
				logger::info("travel: map pick (gym) {:08X}: the map never opened", *g_picking);
				g_picking.reset();
			}
		}
	}

	void OnMapOpened()
	{
		if (!g_picking) {
			return;
		}
		if (auto* tasks = SKSE::GetTaskInterface()) {
			tasks->AddUITask([] { ConfirmPick(); });
		}
	}

	void Install()
	{
		if (!gates::Get().partyTravel || g_mapHooked) {
			return;
		}
		if (!REL::Module::IsVR()) {
			logger::info("travel: the map pick hook knows only SkyrimVR 1.4.15: not hooked (a map pick is the engine's own fast travel)");
			return;
		}
		const auto base = REL::Module::get().base();
		const auto slot = base + kConfirmVtblRva + sizeof(void*);
		const auto cur = *reinterpret_cast<const std::uintptr_t*>(slot);
		const bool slotOk = cur == base + kConfirmRunRva;
		const bool headOk = slotOk && std::memcmp(reinterpret_cast<const void*>(cur), kConfirmRunHead, sizeof kConfirmRunHead) == 0;
		if (!headOk) {
			logger::error("travel: FastTravelConfirmCallback::Run is not as expected (slot +{:X}: {}): the map pick is NOT hooked (the engine's own fast travel runs)", cur - base,
				slotOk ? "its bytes differ" : "the slot differs");
			return;
		}
		g_confirmRun = reinterpret_cast<ConfirmRun_t>(cur);
		REL::safe_write(slot, reinterpret_cast<std::uintptr_t>(&ConfirmThunk));
		g_mapHooked = true;
		logger::info("travel: the map's fast-travel confirm (+{:X}) asks the server for the party's trip", kConfirmRunRva);
	}

	void MapPick(std::uint32_t a_marker)
	{
		std::scoped_lock l(g_lock);
		g_pick = a_marker;
	}

	void RaceAsk(std::uint32_t a_marker, std::int64_t a_atMs)
	{
		std::scoped_lock l(g_lock);
		g_race = RaceAt{ false, a_marker, a_atMs };
	}

	void RaceHire(std::uint32_t a_dest, std::int64_t a_atMs)
	{
		std::scoped_lock l(g_lock);
		g_race = RaceAt{ true, a_dest, a_atMs };
	}

	void OnGameLoaded()
	{
		g_trip.reset();
		g_lastMarkers.clear();
		// (a load starts over: the trips carried out are forgotten, as is what the eyes said. A trip id is the server's ledger's, and a server
		// on a fresh campaign numbers from 1 again: batch-1120-2209's travel-race got a new trip 1, which every game took for the cart trip 1
		// of the scene before, "already done", and acked without moving; the pilot read the old "arrived". A replay of a trip this game
		// did carry out before the load is still found done: it stands at the destination.)
		g_done.clear();
		g_refused.clear(), g_askedReq.clear();
		g_picking.reset();
		g_raceDue.reset();
		g_state = "idle", g_why.clear(), g_tid = 0, g_walkTo.reset();
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size() + g_denies.size();
		g_inbox.clear(), g_denies.clear();
		g_newRun.Set();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != kNs || !gates::Get().partyTravel) {
			return;
		}
		std::istringstream in(a_event.payload);
		if (a_event.name == "go") {
			Go g;
			std::string dest, dspace;
			float       hours{};
			int         by{}, replay{};
			if (in >> g.tid >> g.via >> dest >> by >> hours >> g.x >> g.y >> g.z >> dspace >> replay) {
				g.dest = quests::ToLocal(static_cast<std::uint32_t>(std::stoul(dest, nullptr, 16)));
				if (!g.dest) {
					g.dest = static_cast<std::uint32_t>(std::stoul(dest, nullptr, 16));
					unresolved::Note("travel go", g.dest, unresolved::Kind::kCannot, "its plugin is not in this game: the number is used as it is");
				}
				g.replay = replay != 0;
				// (round 145) `land=<id>:<x>,<y>,<z>;..`: ours, by our id (an old server sends none: the marker)
				std::string extra;
				while (in >> extra) {
					if (!extra.starts_with("land=")) {
						continue;
					}
					std::istringstream es(extra.substr(5));
					std::string        e;
					while (std::getline(es, e, ';')) {
						unsigned id{};
						float    lx{}, ly{}, lz{};
						if (std::sscanf(e.c_str(), "%u:%f,%f,%f", &id, &lx, &ly, &lz) == 4 && id == net::MyId()) {
							g.land = RE::NiPoint3{ lx, ly, lz };
						}
					}
				}
				std::scoped_lock l(g_lock);
				g_inbox.push_back(g);
			} else {
				unresolved::Payload("travel go", a_event.payload);
			}
		} else if (a_event.name == "deny") {
			std::scoped_lock l(g_lock);
			g_denies.push_back(a_event.payload);
		}
	}

	void Want(std::uint32_t a_world, float a_x, float a_y)
	{
		std::scoped_lock l(g_lock);
		g_want = std::make_tuple(a_world, a_x, a_y);
	}

	void Update()
	{
		if (!On()) {
			return;
		}
		auto* p = RE::PlayerCharacter::GetSingleton();
		if (!net::MyId() || !p || !p->Is3DLoaded() || !p->GetParentCell()) {
			return;
		}
		const auto now = SClock::now();
		std::deque<Go>          gos;
		std::deque<std::string> denies;
		std::optional<std::tuple<RE::FormID, float, float>> want;
		std::optional<std::uint32_t> hired;
		std::optional<RE::FormID>    pick;
		std::optional<RaceAt> race;
		{
			std::scoped_lock l(g_lock);
			if (g_newRun.Take()) {
				newrun::Dropped("travel", g_done.size() + g_refused.size() + (g_trip ? 1 : 0));
				g_done.clear();  // (a new run numbers its trips from 1 again: its trip 1 was "already done" until a save was loaded)
				g_refused.clear(), g_askedReq.clear(), g_trip.reset();
			}
			gos.swap(g_inbox), denies.swap(g_denies);
			want.swap(g_want);
			hired.swap(g_hired);
			pick.swap(g_pick);
			race.swap(g_race);
		}
		for (const auto& d : denies) {
			g_state = "denied", g_why = d;
			logger::info("travel: refused: {}", d);
			if (const auto m = partymap::UnknownOf(d, g_askedReq)) {
				g_refused[*m] = std::chrono::duration<double>(now.time_since_epoch()).count();  // (r1093, TripsFromParty)
			}
			Hud("The party cannot travel now (" + d + ")");
		}
		if (race) {
			g_raceDue = race;
		}
		if (g_raceDue) {
			const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count();
			if (ms >= g_raceDue->at) {
				if (g_raceDue->hire) {
					// (as CarriageSystemScript's Game.FastTravel at the end of the driver's talk: the same path from here on)
					hired = g_raceDue->id;
					logger::info("travel: race hire (gym) {:08X}: {} ms after its moment{}", g_raceDue->id, ms - g_raceDue->at,
						g_trip ? std::format(" (trip {} under way here)", g_trip->tid) : std::string());
				} else {
					// (sent whatever this game knows: the race's other asks are on the wire when the winner's `go` arrives; the server alone decides)
					Send("ask", std::format("r{}-{} map {:X}", net::MyId(), ++g_reqs, Server(g_raceDue->id)));
					logger::info("travel: race ask (gym) map {:08X}: sent {} ms after its moment{}", g_raceDue->id, ms - g_raceDue->at,
						g_trip ? std::format(" (trip {} under way here)", g_trip->tid) : std::string());
				}
				g_raceDue.reset();
			}
		}
		if (hired) {
			*hired = Server(*hired);
		}
		if (hired && !g_trip) {
			// the driver's destination (its drop point, or a town's marker) -> that capital; the carriage it leaves from: the nearest
			const Capital* to = nullptr;
			for (const auto& c : kCapitals) {
				if (c.marker == *hired) {
					to = &c;
				}
			}
			static constexpr std::pair<std::uint32_t, std::uint32_t> kDrops[] = { { 0x108D8D, 0x162CE }, { 0xB09FF, 0x4D0F4 }, { 0xB0A00, 0x1C390 }, { 0xB09FE, 0x1C38A }, { 0xB0EF6, 0x38436 } };
			for (const auto& [drop, marker] : kDrops) {
				if (drop == *hired) {
					to = CapitalOf(marker);
				}
			}
			const Capital* from = nullptr;
			float          d = (std::numeric_limits<float>::max)();
			for (const auto& c : kCapitals) {
				const float r = Dist2(c.x, c.y, p->GetPositionX(), p->GetPositionY());
				if (c.stop && &c != to && r < d) {
					d = r, from = &c;
				}
			}
			if (to && from) {
				Send("ask", std::format("h{}-{} cart {:X} {:X}", net::MyId(), ++g_reqs, to->marker, from->marker));
				g_state = "asked", g_why = std::format("a hired carriage from {:08X} to {:08X} ({:.0f} from its stop)", from->marker, to->marker, d);
			} else if (auto* dest = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(*hired) ? quests::ToLocal(*hired) : *hired)) {
				// not a carriage to a capital (a quest's or a DLC ferry's Game.FastTravel): this player alone, as the engine's own would
				Queue("ObjectReference.MoveTo", 0x14, { Form(dest->GetFormID()), Float(0.0f), Float(0.0f), Float(0.0f), Bool(true) });
				g_why = std::format("a script's fast travel to {:08X} (not a capital's carriage): this player alone", dest->GetFormID());
			} else {
				g_why = std::format("a script's fast travel to {:08X}: no such reference", *hired);
			}
			logger::info("travel: {}", g_why);
		}
		if (pick) {
			if (g_trip || g_picking) {
				logger::info("travel: map pick (gym) {:08X} ignored: {}", *pick, g_trip ? "a trip is in progress" : "a pick is in progress");
			} else if (auto* q = RE::UIMessageQueue::GetSingleton()) {
				q->AddMessage(RE::MapMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kShow, nullptr);
				g_picking = *pick, g_pickAt = now;
				logger::info("travel: map pick (gym) {:08X}: opening the map", *pick);
			}
		}
		Picking(now);
		for (const auto& g : gos) {
			if (g_trip && g_trip->tid == g.tid) {
				continue;
			}
			Start(g, p);
		}
		if (want && !g_trip) {
			Choose(p, std::get<0>(*want), std::get<1>(*want), std::get<2>(*want));
		}
		Carry(p, now);
		if (now >= g_nextSeen && !Loading()) {
			g_nextSeen = now + kSeenEvery;
			SendSeen(p, now);
		}
		auto esc = [](std::string s) {
			for (char& c : s) {
				if (c == '"' || c == '\\' || static_cast<unsigned char>(c) < 0x20) {
					c = ' ';
				}
			}
			return s;
		};
		auto j = std::format("{{\"on\":true,\"state\":\"{}\",\"tid\":{},\"why\":\"{}\",\"walkto\":{},\"walkto_world\":{}}}", g_state, g_tid, esc(g_why),
			g_walkTo ? std::format("[{:.0f},{:.0f},{:.0f}]", g_walkTo->x, g_walkTo->y, g_walkTo->z) : std::string("null"),
			g_walkTo && g_walkToWorld ? std::format("\"{:X}\"", g_walkToWorld) : std::string("null"));
		std::scoped_lock l(g_lock);
		g_json = std::move(j);
	}

	namespace
	{
		// (the VM thread) Game.FastTravel in place of the engine's: the carriage's ride ends in a party request; anything else moves
		// this player alone as before (MoveTo; no clock: the old fast travel's report is not sent).
		void FastTravelNative(RE::StaticFunctionTag*, RE::TESObjectREFR* a_dest)
		{
			if (!a_dest) {
				return;
			}
			if (On() && net::MyId()) {
				std::scoped_lock l(g_lock);
				g_hired = a_dest->GetFormID();  // (local: made a server id on the game thread)
				return;
			}
			Queue("ObjectReference.MoveTo", 0x14, { Form(a_dest->GetFormID()), Float(0.0f), Float(0.0f), Float(0.0f), Bool(true) });
		}
	}

	bool RegisterPapyrus(RE::BSScript::IVirtualMachine* a_vm)
	{
		if (!a_vm || !gates::Get().partyTravel) {
			return true;
		}
		a_vm->RegisterFunction("FastTravel", "Game", FastTravelNative);
		logger::info("travel: Game.FastTravel is ours (a hired carriage asks the server for the party's trip)");
		return true;
	}

	std::string Json()
	{
		if (!gates::Get().partyTravel) {
			return "null";
		}
		std::scoped_lock l(g_lock);
		return g_json;
	}
}
