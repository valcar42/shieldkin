#include "Doors.h"

#include "Arbitration.h"
#include "Avatars.h"
#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "PuppetRules.h"
#include "Quests.h"
#include "RotorRules.h"
#include "StatePipe.h"
#include "Tune.h"

#include "sk/net/World.h"
#include "Sim.h"
#include "Unresolved.h"

#include <algorithm>
#include <atomic>
#include <cctype>
#include <chrono>
#include <cmath>
#include <deque>
#include <filesystem>
#include <map>
#include <mutex>
#include <optional>
#include <set>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::doors
{
	namespace
	{
		namespace W = sk::net::world;
		using Clock = std::chrono::steady_clock;
		using sk::net::CmdArg;
		using sk::net::EngineCmd;

		// The puzzle scripts whose state is the face shown ("position01".. "position03", "busy" while turning), one
		// face on per activation: the Nordic pillars and the claw doors' rings (HallofStoriesDiskScript; their rings
		// turn only for the player: set here with our own player as the one who activates).
		constexpr const char* kRotors[] = { "defaultPuzzlePillarScript", "HallofStoriesDiskScript", "defaultPuzzlePillarNoFurn",
			"defaultPuzzlePillarPullBarNoFurn", "BFBPuzzle01Pillar", "DLC2dunKolbjornPuzzlePillarScript", "dunHalldirPuzzlePillar",
			"dunKarthspirePillarPuzzle", "dunSkuldafnPuzzlePillarTwoStage", "dunShroudHearthSpinner", "dunSkuldafnPuzzlePillar01Script" };
		// Gates and bars that toggle on each activation, their state the script's: the face numbers are their states'
		// places here (Nordic portcullises and secret-room doors not driven by default2StateActivator; a door's bar).
		struct Toggle
		{
			const char* script;
			const char* states[2];
		};
		constexpr Toggle kToggles[] = { { "NorPortcullisSCRIPT", { "downposition", "upposition" } }, { "doorBar", { "down", "up" } } };
		// A claw door: opened (state "done") by the one with the claw, the rings at their solve faces; elsewhere its
		// own openDoor() opens it (the door's animations, the quest's stage).
		constexpr const char* kKeyhole = "HallofStoriesKeyholeScript";
		constexpr const char* kTwoState = "default2StateActivator";

		std::mutex g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken

		struct Read
		{
			std::string_view name;  // W::kDoor, kRotor, kSolved, kSetOpen
			W::State         s;
			bool             settled{ true };  // (a door swinging, a ring turning: not yet)
			bool             ring{};           // (r1000) one of kRotors: its face is the server's
		};

		RE::BSTSmartPointer<RE::BSScript::Object> Script(RE::TESObjectREFR* a_ref, const char* a_name)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			auto* policy = vm ? vm->GetObjectHandlePolicy() : nullptr;
			RE::BSTSmartPointer<RE::BSScript::Object> obj;
			if (a_ref && policy) {
				const auto handle = policy->GetHandleForObject(static_cast<RE::VMTypeID>(a_ref->GetFormType()), a_ref);
				if (!handle || !vm->FindBoundObject(handle, a_name, obj)) {
					obj.reset();
				}
			}
			return obj;
		}

		bool IsLoadDoor(RE::TESObjectREFR* a_ref)
		{
			auto* tp = a_ref ? a_ref->extraList.GetByType<RE::ExtraTeleport>() : nullptr;
			return tp && tp->teleportData;
		}

		// The state this game has of a reference worth sharing (none: not one we share).
		std::optional<Read> State(RE::TESObjectREFR* a_ref, bool a_twoState)
		{
			auto* base = a_ref ? a_ref->GetBaseObject() : nullptr;
			if (!base) {
				return std::nullopt;
			}
			const auto form = quests::ToServer(a_ref->GetFormID());
			if (!form) {
				return std::nullopt;
			}
			if (base->Is(RE::FormType::Door) || base->Is(RE::FormType::Container)) {
				Read r{ W::kDoor, { form, 2, a_ref->IsLocked() ? 1 : 0 } };
				if (base->Is(RE::FormType::Door) && !IsLoadDoor(a_ref)) {
					using O = RE::BGSOpenCloseForm::OPEN_STATE;
					const auto o = RE::BGSOpenCloseForm::GetOpenState(a_ref);
					r.s.a = o == O::kOpen || o == O::kOpening ? 1 : 0;
					r.settled = o != O::kOpening && o != O::kClosing;
				}
				return r;
			}
			const auto stateOf = [](const RE::BSTSmartPointer<RE::BSScript::Object>& a_obj) {
				std::string st = a_obj->currentState.c_str();
				std::transform(st.begin(), st.end(), st.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
				return st;
			};
			for (const char* name : kRotors) {
				if (auto obj = Script(a_ref, name)) {
					const auto st = stateOf(obj);
					if (st.size() == 10 && st.starts_with("position0") && st[9] >= '1' && st[9] <= '9') {
						return Read{ W::kRotor, { form, st[9] - '0' }, true, true };
					}
					return Read{ W::kRotor, { form, 0 }, false, true };  // (busy turning, or not set up: its cell hasn't loaded)
				}
			}
			for (const auto& t : kToggles) {
				if (auto obj = Script(a_ref, t.script)) {
					const auto st = stateOf(obj);
					const int  at = st == t.states[0] ? 1 : st == t.states[1] ? 2 : 0;
					return Read{ W::kRotor, { form, at }, at != 0 };
				}
			}
			if (auto obj = Script(a_ref, kKeyhole)) {
				const auto st = stateOf(obj);
				return Read{ W::kSolved, { form, st == "done" ? 1 : 0 }, st != "busy" };
			}
			if (a_twoState && gates::Get().act2Settle) {
				// (mq-run round 286) where it is heading, never the raw isOpen mid-move (Bjorn's "SetOpen 0" 6.3 s into Karthspire's 11.3 s
				// lowering, batch-1202-1033); not news while a told value is being put on (TwoStateQuiet: our watch is our activation's)
				if (const auto open = quests::TwoStateOpenOf(a_ref)) {
					return Read{ W::kSetOpen, { form, *open ? 1 : 0 }, !quests::TwoStateQuiet(a_ref, true) };
				}
				return std::nullopt;
			}
			if (a_twoState) {
				if (auto obj = Script(a_ref, kTwoState)) {
					const auto* v = obj->GetProperty("isOpen");
					if (v && v->IsBool()) {
						return Read{ W::kSetOpen, { form, v->GetBool() ? 1 : 0 } };
					}
				}
			}
			return std::nullopt;
		}

		bool Same(const Read& a_r, const W::State& a_s) { return a_r.s.a == a_s.a && (a_r.name != W::kDoor || a_s.b < 0 || a_r.s.b == a_s.b); }  // (b < 0: the lock isn't part of what was told)

		// Our activations' references (and what they drive), watched until they settle: each settled state that
		// isn't what the party already has goes to the others.
		struct Watched
		{
			Clock::time_point until;
			bool              chained{};  // reached through another's activation (a lever's script): two-state too
			bool              lockedAt{};  // locked when watched (a load door or a container is news only once unlocked)
		};
		std::map<RE::FormID, Watched>                         g_watched;   // local id
		std::map<std::pair<std::string, RE::FormID>, W::State> g_known;    // (name, server id): the party's latest
		Clock::time_point                                     g_chainUntil;
		RE::NiPoint3                                          g_chainAt;

		// Another game's states not yet so here: set once the reference's 3D has been loaded a moment.
		struct Wanted
		{
			std::string       name;
			W::State          s;
			std::uint16_t     from{};
			Clock::time_point loadedAt{}, tried{};
			int               tries{ 0 };
			rotorrules::Walk  walk{};    // (r1000) a ring's or a pillar's tries ([Experimental] RotorByWord)
			bool              parked{};  // (DoorFacts' player-use half, unconditional since r882) the tries are used up for this load of it: held until it loads again
		};
		std::map<RE::FormID, Wanted> g_wanted;  // server id
		std::set<RE::FormID> g_solvedSaid;      // server id: (r1005) keyholes solved here, said once in the log
		// (r1000) our own presses of a ring or a pillar this screen has not answered yet: when the first was made, and how many. For the log.
		struct Pressed
		{
			Clock::time_point at;
			int               n{ 0 };
		};
		std::map<RE::FormID, Pressed> g_pressed;  // server id
		struct WantedLock
		{
			int               level{};
			Clock::time_point loadedAt{};
		};
		std::map<RE::FormID, WantedLock> g_wantedLock;  // server id: the story's SetLockLevel for a reference not loaded when it ran
		std::uint64_t                g_sent = 0, g_applied = 0, g_gaveUp = 0, g_parked = 0;
		// (DoorFacts' player-use half, unconditional since r882) Two of us at one door at once: what we told and have not yet had back from the server, and the ones
		// whose server order had another's state come in meanwhile (ours is later: when ours comes back it is set again, the other's undone).
		std::map<std::pair<std::string, std::uint32_t>, Clock::time_point> g_sentAt;
		std::set<std::pair<std::string, std::uint32_t>>                    g_overruled;

		void Watch(RE::TESObjectREFR* a_ref, bool a_chained)
		{
			if (!a_ref) {
				return;
			}
			const bool fresh = !g_watched.contains(a_ref->GetFormID());
			auto&      w = g_watched[a_ref->GetFormID()];
			if (fresh) {
				w.lockedAt = a_ref->IsLocked();
			}
			// (a lock is picked in a menu that can take a while)
			w.until = (std::max)(w.until, Clock::now() + (a_ref->IsLocked() ? std::chrono::seconds(180) : std::chrono::seconds(20)));
			w.chained = w.chained || a_chained;
		}

		// Load-door travel: the door our player last used, and the load doors near us (in this space) a moment ago.
		struct Near
		{
			RE::FormID door;
			RE::FormID space;
		};
		std::optional<std::pair<RE::FormID, Clock::time_point>> g_used;
		std::vector<Near>                                       g_near;
		RE::FormID                                              g_space = 0;
		Clock::time_point                                       g_nearAt, g_movedAt;
		std::optional<Clock::time_point>                        g_spaceChanged;

		int g_mineLogged = 0;
		std::atomic<int> g_npcUseLogged{ 0 };  // (r940)

		struct ActivateSink final : RE::BSTEventSink<RE::TESActivateEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESActivateEvent* a_event, RE::BSTEventSource<RE::TESActivateEvent>*) override
			{
				if (!a_event || !a_event->objectActivated || !a_event->actionRef || !net::Enabled() || net::MyId() == 0) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto*      by = a_event->actionRef.get();
				auto*      what = a_event->objectActivated.get();
				auto*      player = RE::PlayerCharacter::GetSingleton();
				const bool mine = by == player;
				// (r992, [Experimental] ToldUseNotOurs) the server's word being shown, not a use: nothing erased, chained, watched or told
				if (mine && gates::Get().toldUseNotOurs && arbitration::TellingNow()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				if (mine) {
					arbitration::OnOurActivateEvent(what);  // (r1049)
				}
				// (an NPC here, where the party is: AI elsewhere in the world goes through doors unloaded, unseen)
				// (r882: the DoorFacts gate is retired: an NPC this game's engine runs is no source of a door fact; r880 category 7)
				// (the world host is no exception (mq-run round 35, the world host list): an NPC's door use is told only by the game whose engine
				// runs that NPC: never for a replica (another game's) nor a server-driven puppet (the server's sim decides its doors); a puppet's
				// use in this engine is this game's divergence, not a fact. Round 32: the host's engine ran Hadvar's lever pull against the server's.)
				const bool runsHere = by->As<RE::Actor>() && !npcs::IsReplica(by) && !npcs::IsServerDriven(by);
				const bool noHost = gates::Get().noHostWords;  // (r940: no game tells an NPC's use; the host is not asked for)
				const bool npcUse = by->As<RE::Actor>() && !avatars::IsBody(by) && !mine && what->Is3DLoaded() && !IsLoadDoor(what);
				const bool hostNpc = npcUse && puppet::TellsNpcUse(noHost, !noHost && net::IsWorldHost(), runsHere, gates::Get().hostNpcDoorsOwnOnly);
				if (noHost && npcUse && g_npcUseLogged.load(std::memory_order_relaxed) < 60) {
					++g_npcUseLogged;
					logger::info("doors: {:08X} used {:08X} in this engine: not told, an NPC's use is the server's (NoHostWords)", by->GetFormID(), what->GetFormID());
				}
				const bool chained = !by->As<RE::Actor>() && Clock::now() < g_chainUntil && what->GetPosition().GetDistance(g_chainAt) < 4096.0f;
				if (!mine && !hostNpc && !chained) {
					return RE::BSEventNotifyControl::kContinue;
				}
				if (mine && sim::OnPlayerActivate(quests::ToServer(what->GetFormID()), what->As<RE::Actor>() != nullptr)) {
					return RE::BSEventNotifyControl::kContinue;  // a server-driven door: the sim predicts it and the server decides (Sim.h)
				}
				if (mine && g_mineLogged++ < 200) {
					logger::info("doors: our player activated {:08X}", what->GetFormID());
				}
				if (mine) {
					if (const auto f = quests::ToServer(what->GetFormID())) {
						const auto st = State(what, false);
						const bool ring = st && st->ring;
						if (rotorrules::OwnUseDrops(gates::Get().rotorByWord, ring || (st && st->name == W::kSolved), gates::Get().playerUseInput)) {
							g_wanted.erase(f);  // (our player's use is newer than a state told to us and still waiting: it is not set over theirs)
						}
						if (ring) {
							if (auto& p = g_pressed[f]; p.n++ == 0) {
								p.at = Clock::now();
							}
						}
					}
				}
				if (mine) {
					g_chainUntil = Clock::now() + std::chrono::seconds(5), g_chainAt = player->GetPosition();
					if (IsLoadDoor(what)) {
						g_used = { what->GetFormID(), Clock::now() };
					}
				}
				Watch(what, chained);
				if (auto* kids = what->extraList.GetByType<RE::ExtraActivateRefChildren>()) {
					for (auto* k : kids->children) {
						if (k) {
							Watch(k->activateRef.get().get(), chained);
						}
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		} g_activateSink;

		// A lock that changed by itself (a resident locking up at night, in the game that simulates them; a script): watched like an
		// activation, so Tell() sends it if it isn't what the party has. ([Experimental] DoorLocks; qMQ202az: Solitude's doors differed
		// between the games every 20-60 s all run, each one corrected by the server's reconcile and undone again.)
		struct LockSink final : RE::BSTEventSink<RE::TESLockChangedEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESLockChangedEvent* a_event, RE::BSTEventSource<RE::TESLockChangedEvent>*) override
			{
				if (!a_event || !a_event->lockedObject || !gates::Get().doorLocks || !net::Enabled() || net::MyId() == 0) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* ref = a_event->lockedObject.get();
				if (!ref || !ref->Is3DLoaded() || g_wanted.contains(quests::ToServer(ref->GetFormID())) || IsLoadDoor(ref)) {
					return RE::BSEventNotifyControl::kContinue;
				}
				Watch(ref, false);
				return RE::BSEventNotifyControl::kContinue;
			}
		} g_lockSink;

		void Send(std::string_view a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(W::kWorldNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		void Tell()
		{
			const auto now = Clock::now();
			for (auto it = g_watched.begin(); it != g_watched.end();) {
				auto*      ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(it->first);
				const auto r = ref ? State(ref, it->second.chained) : std::nullopt;
				// (one being set as told isn't news; nor a claw door not opened, nor a load door's or chest's use)
				const bool news = r && r->settled && !g_wanted.contains(r->s.form) && !(r->name == W::kSolved && r->s.a == 0) &&
				                  !(r->name == W::kDoor && statepipe::Owns(sk::net::state::Cls::kDoor) && statepipe::Owns(sk::net::state::Cls::kLock)) &&  // (the pipeline tells doors and locks)
				                  !(r->name != W::kDoor && statepipe::Owns(sk::net::state::Cls::kAct2)) &&  // ... and two-state activators and puzzles
				                  !(r->name == W::kRotor && gates::Get().playerUseInput);  // (r586: a pillar's face is the server's; our press went as input)
				if (news && r->name == W::kSolved && rotorrules::SolvedIsServers(gates::Get().solvedByWord, gates::Get().playerUseInput)) {
					if (g_solvedSaid.insert(r->s.form).second) {  // (r1005: once a keyhole, not each frame it is watched)
						logger::info("doors: {:08X} Solved here: not told, the server's fact says it (SolvedByWord)", it->first);
					}
				} else if (news) {
					const auto key = std::make_pair(std::string(r->name), r->s.form);
					const auto k = g_known.find(key);
					const bool lockOnly = r->name == W::kDoor && r->s.a == 2;
					if (k == g_known.end() ? !lockOnly || r->s.b != static_cast<int>(it->second.lockedAt) : !Same(*r, k->second)) {
						g_known[key] = r->s;
						g_sentAt[key] = now;
						Send(r->name, W::ToPayload(r->name, r->s));
						++g_sent;
						logger::info("doors: {:08X} {} {} {} here: told the others", it->first, r->name, r->s.a, r->s.b);
					}
				}
				it = now > it->second.until ? g_watched.erase(it) : std::next(it);
			}
		}

		void Queue(std::string a_native, std::uint32_t a_target, std::vector<CmdArg> a_args)
		{
			EngineCmd c;
			c.native = std::move(a_native), c.target = a_target, c.args = std::move(a_args);
			quests::OnCommand(std::move(c));
		}
		CmdArg Int(int a_v)
		{
			CmdArg a;
			a.kind = CmdArg::Kind::kInt, a.i = a_v;
			return a;
		}
		CmdArg Bool(bool a_v)
		{
			CmdArg a;
			a.kind = CmdArg::Kind::kBool, a.i = a_v;
			return a;
		}
		CmdArg Float(float a_v)
		{
			CmdArg a;
			a.kind = CmdArg::Kind::kFloat, a.f = a_v;
			return a;
		}
		CmdArg Form(std::uint32_t a_v)
		{
			CmdArg a;
			a.kind = CmdArg::Kind::kForm, a.form = a_v;
			return a;
		}

		void Apply()
		{
			const auto now = Clock::now();
			for (auto it = g_wantedLock.begin(); it != g_wantedLock.end();) {
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(it->first));
				if (!ref) {
					unresolved::Ref("engine command lock level", it->first, unresolved::kPlaced, "held, set once it is here");
				}
				if (!ref || !ref->Is3DLoaded()) {
					it->second.loadedAt = {};
					++it;
					continue;
				}
				if (it->second.loadedAt == Clock::time_point{}) {
					it->second.loadedAt = now;
				}
				if (now - it->second.loadedAt < std::chrono::milliseconds(1500)) {
					++it;
					continue;
				}
				logger::info("doors: {:08X} loaded: setting the lock level the story set while it was away ({})", it->first, it->second.level);
				Queue("ObjectReference.SetLockLevel", it->first, { Int(it->second.level) });
				it = g_wantedLock.erase(it);
			}
			for (auto it = g_wanted.begin(); it != g_wanted.end();) {
				auto& w = it->second;
				if (w.name == W::kDoor) {  // (r1126, DoorLedgerWins) the server's fact is newer than a word still waiting here: the state pipeline shows it
					const bool on = gates::Get().doorLedgerWins;
					const int  ledger = statepipe::LedgerValue(sk::net::state::Cls::kDoor, it->first);
					if (!sk::net::state::StoryWantStands(on, w.s.a, ledger)) {
						logger::info("doors: {:08X} {} {} as #{} told is not set here: the server's fact is {} (DoorLedgerWins)", it->first, w.name, w.s.a, w.from, ledger);
						it = g_wanted.erase(it);
						continue;
					}
					if (!sk::net::state::StoryWantStands(on, w.s.b, statepipe::LedgerValue(sk::net::state::Cls::kLock, it->first))) {
						w.s.b = -1;  // (its lock the same)
					}
				}
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(it->first));
				if (!ref) {
					unresolved::Ref("world state", it->first, unresolved::kPlaced, "held, set once it is here");
				}
				if (!ref || !ref->Is3DLoaded()) {
					w.loadedAt = {};
					w.tries = 0, w.parked = false, w.walk = {};  // (the next load of it starts over: the state is applied when the door is here)
					++it;
					continue;
				}
				if (w.loadedAt == Clock::time_point{}) {
					w.loadedAt = now;  // (its scripts' OnCellLoad set them up first: a pillar's starting face)
				}
				const auto r = State(ref, true);
				if (r && r->settled && Same(*r, w.s)) {
					logger::info("doors: {:08X} is {} {} {} here as #{} told", it->first, w.name, w.s.a, w.s.b, w.from);
					++g_applied;
					g_pressed.erase(it->first);
					it = g_wanted.erase(it);
					continue;
				}
				if (r && r->ring && w.name == W::kRotor && gates::Get().rotorByWord) {  // (r1000, RotorRules.h)
					const auto next = rotorrules::Next(w.walk, { std::chrono::duration<double>(now.time_since_epoch()).count(), r->s.a, r->settled,
																   statepipe::LoadedFor(it->first), statepipe::LedgerValue(sk::net::state::Cls::kAnim, it->first) == 1 });
					if (next == rotorrules::Do::kDrop) {
						logger::info("doors: {:08X} opened while it turned: {} {} as #{} told is not shown in this load of it (told again at the next)", it->first, w.name, w.s.a, w.from);
						g_pressed.erase(it->first);
						it = g_wanted.erase(it);
						continue;
					}
					if (next == rotorrules::Do::kPark) {
						logger::warn("doors: {:08X} still {} here, not {} as #{} told: held until it loads again", it->first, r->s.a, w.s.a, w.from);
						++g_parked;
					}
					if (next != rotorrules::Do::kTurn) {
						++it;
						continue;
					}
					w.tries = w.walk.tries;
				} else {
					// (2.5, 5, 10, then every 20 s: DoorFacts' backoff, unconditional since r882)
					const auto gap = std::chrono::milliseconds(2500) * (1 << (std::min)(w.tries, 3));
					if (!r || w.parked || now - w.loadedAt < std::chrono::milliseconds(1500) || now - w.tried < gap) {
						++it;
						continue;
					}
					if (!r->settled) {  // (still moving: look again in a moment)
						++it;
						continue;
					}
					if (++w.tries > 8) {
						logger::warn("doors: {:08X} still {} {} here, not {} {} as #{} told: held until it loads again", it->first, r->s.a, r->s.b, w.s.a, w.s.b, w.from);
						w.parked = true;
						++g_parked;
						++it;
						continue;
					}
				}
				w.tried = now;
				// (r992) Said before it is done, and `w` / `it` are not read after it: a rotor's activation below raises the engine's activate
				// event at once, and that event's sink may erase this very entry (g_wanted.erase in ActivateSink: our player's own use does, and
				// before ToldUseNotOurs the told one did). The old order read the erased entry for its log line: a use-after-free that took
				// down all three games of probe-r974-lever-one-run on build 460b. The walk goes on from the next id whatever was erased.
				const RE::FormID id = it->first;
				logger::info("doors: {:08X} {} {} {} here, #{} has {} {}: setting it (try {})", id, w.name, r->s.a, r->s.b, w.from, w.s.a, w.s.b, w.tries);
				if (const auto p = r->ring ? g_pressed.find(id) : g_pressed.end(); p != g_pressed.end()) {
					logger::info("doors: {:08X} turns here {:.2f} s after our press of it ({} since; RotorByWord {})", id,
						std::chrono::duration<double>(now - p->second.at).count(), p->second.n, gates::Get().rotorByWord ? 1 : 0);
					g_pressed.erase(p);
				}
				if (w.name == W::kDoor) {
					// (unlocked before it's opened; locked once it's shut)
					if (w.s.b >= 0 && r->s.b != w.s.b && !w.s.b) {
						Queue("ObjectReference.Lock", id, { Bool(false), Bool(false) });
					}
					if (w.s.a != 2 && r->s.a != w.s.a) {
						Queue("ObjectReference.SetOpen", id, { Bool(w.s.a == 1) });
					}
					if (w.s.b >= 0 && r->s.b != w.s.b && w.s.b) {
						Queue("ObjectReference.Lock", id, { Bool(true), Bool(false) });
					}
				} else if (w.name == W::kRotor) {
					// one face on, as our player's use turns it (the rings turn only for the player); the engine's own
					// activation: Papyrus' Activate from outside a script did nothing here (doors-probe, 2026-10-27)
					// (r586) as told, not our player's press: never sent to the server as one (arbitration::ActivateAsTold)
					arbitration::ActivateAsTold(ref);
				} else if (w.name == W::kSolved) {
					Queue(std::string(kKeyhole) + ".openDoor", id, {});
				}
				it = g_wanted.upper_bound(id);
			}
		}

		// ---- party travel ----------------------------------------------------------------------------------

		RE::FormID SpaceOf(RE::TESObjectREFR* a_ref)
		{
			auto* cell = a_ref ? a_ref->GetParentCell() : nullptr;
			if (!cell) {
				return 0;
			}
			if (cell->IsInteriorCell()) {
				return cell->GetFormID();
			}
			auto* ws = a_ref->GetWorldspace();
			return ws ? ws->GetFormID() : 0;
		}

		bool FollowOn() { return tune::Get("party.followDoors", 1.0f) != 0.0f; }
		// [Party] FollowRange: a trip pulls only a player within this many units of the door it went through (same space); 0 = anyone
		float FollowRange()
		{
			static const float r = static_cast<float>(GetPrivateProfileIntA("Party", "FollowRange", static_cast<int>(W::kDefaultFollowRange), "Data/SKSE/Plugins/ShieldKin.ini"));
			return r;
		}
		bool OptedOut() { return GetPrivateProfileIntA("Party", "FollowDoors", 1, "Data/SKSE/Plugins/ShieldKin.ini") == 0; }
		// A game relaunched on an older save is taken to where the party last went through a load door ([Party] RejoinTravel=0: not).
		bool RejoinOn() { return GetPrivateProfileIntA("Party", "RejoinTravel", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0; }

		void SendFollow(RE::TESObjectREFR* a_door, std::string_view a_how)
		{
			auto* tp = a_door->extraList.GetByType<RE::ExtraTeleport>();
			auto  arrival = tp && tp->teleportData ? tp->teleportData->linkedDoor.get() : RE::NiPointer<RE::TESObjectREFR>{};
			if (!arrival) {
				return;
			}
			const W::Follow f{ quests::ToServer(a_door->GetFormID()), quests::ToServer(arrival->GetFormID()) };
			if (!f.door || !f.arrival) {
				return;
			}
			Send(W::kFollow, W::ToPayload(f));
			logger::info("doors: we went through {:08X} ({}; out by {:08X}): the party follows", a_door->GetFormID(), a_how, arrival->GetFormID());
		}

		// Did our player just come through a load door? On arriving in another space (an interior cell, or a
		// worldspace), at the arrival spot of a load door we used or stood by, whose other side is here.
		void DetectTrip()
		{
			auto*      player = RE::PlayerCharacter::GetSingleton();
			const auto now = Clock::now();
			if (!player || !player->Is3DLoaded() || !player->GetParentCell()) {
				return;
			}
			const auto space = SpaceOf(player);
			if (space != g_space) {
				if (g_space) {
					g_spaceChanged = now;
				}
				g_space = space;
			}
			if (g_spaceChanged && now - *g_spaceChanged > std::chrono::seconds(10)) {
				g_spaceChanged.reset();
			}
			if (g_spaceChanged && !RE::UI::GetSingleton()->IsMenuOpen(RE::LoadingMenu::MENU_NAME)) {
				std::vector<RE::FormID> candidates;
				if (g_used && now - g_used->second < std::chrono::seconds(30)) {
					candidates.push_back(g_used->first);
				}
				for (const auto& n : g_near) {
					if (n.space != space) {
						candidates.push_back(n.door);
					}
				}
				const auto pos = player->GetPosition();
				for (auto id : candidates) {
					auto* door = RE::TESForm::LookupByID<RE::TESObjectREFR>(id);
					auto* tp = door ? door->extraList.GetByType<RE::ExtraTeleport>() : nullptr;
					auto  to = tp && tp->teleportData ? tp->teleportData->linkedDoor.get() : RE::NiPointer<RE::TESObjectREFR>{};
					if (!to || SpaceOf(to.get()) != space || pos.GetDistance(tp->teleportData->position) > 600.0f) {
						continue;
					}
					const bool used = g_used && g_used->first == id;
					g_spaceChanged.reset(), g_used.reset(), g_near.clear();
					if (now - g_movedAt < std::chrono::seconds(15)) {
						logger::info("doors: through {:08X}, moved there by the party: not a trip of ours", id);
					} else if (FollowOn() && net::PlayerCount() > 1) {
						SendFollow(door, used ? "used" : "walked into");
					}
					return;
				}
			}
			if (!g_spaceChanged && now - g_nearAt > std::chrono::milliseconds(500)) {  // (the old space's, until we know)
				g_nearAt = now;
				g_near.clear();
				RE::TES::GetSingleton()->ForEachReferenceInRange(player, 1024.0f, [&](RE::TESObjectREFR* r) {
					if (r && IsLoadDoor(r)) {
						g_near.push_back({ r->GetFormID(), space });
					}
					return RE::BSContainer::ForEachResult::kContinue;
				});
			}
		}

		// A trip of another's for us to follow, from where it was heard until we're there.
		struct Trip
		{
			W::Follow         f;
			std::uint16_t     from{};
			Clock::time_point heard;
			enum class Step { kWaiting, kFading, kMoving, kArriving } step{ Step::kWaiting };
			Clock::time_point at{};
			bool              noted{};
			RE::NiPoint3      spot;
			float             heading{};
			bool              ranged{ true };  // only a player near the door is pulled (not a rejoin: that game is somewhere else on purpose)
			bool              force{};  // a respawn: go whether or not we are "there" already, or opted out of following
		};
		std::optional<Trip> g_trip, g_next;  // (one heard while we're on the way: the next)
		std::uint64_t       g_followed = 0;

		W::Busy BusyNow(RE::PlayerCharacter* a_player)
		{
			auto*   ui = RE::UI::GetSingleton();
			W::Busy b;
			b.loading = !a_player->Is3DLoaded() || !a_player->GetParentCell() || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
			for (auto name : { RE::DialogueMenu::MENU_NAME, RE::ContainerMenu::MENU_NAME, RE::BarterMenu::MENU_NAME, RE::LockpickingMenu::MENU_NAME,
					 RE::BookMenu::MENU_NAME, RE::GiftMenu::MENU_NAME, RE::TrainingMenu::MENU_NAME, RE::MessageBoxMenu::MENU_NAME, RE::CraftingMenu::MENU_NAME,
					 RE::SleepWaitMenu::MENU_NAME, RE::RaceSexMenu::MENU_NAME, RE::InventoryMenu::MENU_NAME, RE::MagicMenu::MENU_NAME, RE::MapMenu::MENU_NAME }) {
				b.menu = b.menu || ui->IsMenuOpen(name);
			}
			b.menu = b.menu || ui->GameIsPaused();
			b.combat = a_player->IsInCombat();
			// A bot's pilot keeps Data/SKSE/Plugins/ShieldKin-busy[-<name>].txt while a trained brain plays a stretch
			// (tools/linux/pilot.py); a file older than 10 minutes is a pilot that died, not a stretch.
			{
				static const std::string busyFile = [] {
					const char* name = std::getenv("SHIELDKIN_NAME");
					return name && *name ? std::format("Data/SKSE/Plugins/ShieldKin-busy-{}.txt", name) : std::string("Data/SKSE/Plugins/ShieldKin-busy.txt");
				}();
				std::error_code ec;
				const auto      t = std::filesystem::last_write_time(busyFile, ec);
				b.playing = !ec && std::filesystem::file_time_type::clock::now() - t < std::chrono::minutes(10);
			}
			auto* st = a_player->AsActorState();
			b.held = !quests::MovementEnabled() || a_player->IsDead() || a_player->IsOnMount() ||
			         (st && (st->IsBleedingOut() || st->GetSitSleepState() != RE::SIT_SLEEP_STATE::kNormal));
			return b;
		}

		// Our place among those following (the one who went through stands on the arrival spot).
		int Slot(std::uint16_t a_leader)
		{
			std::set<std::uint16_t> ids{ net::MyId() };
			for (const auto& s : net::LastSeen()) {
				ids.insert(s.id);
			}
			ids.erase(a_leader);
			return 1 + static_cast<int>(std::distance(ids.begin(), ids.find(net::MyId())));
		}

		void Fade(bool a_out)
		{
			// Out: to black in 0.5 s, held (VR's FadeOutGameRemain, as MQ101's VR scripts hold black before a move); in:
			// from black in 0.5 s. Never a cut: a warp in a headset is jarring.
			Queue(a_out && REL::Module::IsVR() ? "Game.FadeOutGameRemain" : "Game.FadeOutGame", 0, { Bool(a_out), Bool(true), Float(0.0f), Float(0.5f) });
		}

		// The party's last trip that left us behind (out of FollowRange): who, which door, where, and the space it goes to. A player
		// gets the HUD line "X went through Y" and can walk there; the eyes carry it so a bot's pilot does too (mq-run round 46, leg 0
		// batch-1125-2350: the host went into Helgen Keep with Bjorn 4836 and Freya 5795 from the door; neither was pulled, neither
		// knew, and both took 'Escape Helgen' to the cave's far exit and stood there to the leg's end).
		struct Behind
		{
			std::string       who;
			RE::FormID        door{};
			RE::NiPoint3      pos{};
			RE::FormID        space{};  // where the door goes (SpaceOf its arrival): there, we're not behind any more
			RE::FormID        doorSpace{};  // the door's own space
			Clock::time_point at{};
		};
		std::mutex            g_behindLock;
		std::optional<Behind> g_behind;

		void Follow()
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!g_trip || !player) {
				return;
			}
			auto&      t = *g_trip;
			const auto now = Clock::now();
			auto*      door = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(t.f.door));
			auto*      to = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(t.f.arrival));
			auto*      tp = door ? door->extraList.GetByType<RE::ExtraTeleport>() : nullptr;
			if (!door || !to || !tp || !tp->teleportData) {
				unresolved::Ref("world follow", door ? t.f.arrival : t.f.door, unresolved::kPlaced, "LOST: the trip is not followed");
				logger::warn("doors: #{} went through {:08X} to {:08X}; not load doors here: not followed", t.from, t.f.door, t.f.arrival);
				g_trip.reset();
				return;
			}
			const auto& arrival = *tp->teleportData;
			const bool  inside = to->GetParentCell() && to->GetParentCell()->IsInteriorCell();
			const bool  there = SpaceOf(player) == SpaceOf(to) && (inside || player->GetPosition().GetDistance(arrival.position) < 4096.0f);
			const auto  who = net::NameOf(t.from).empty() ? std::format("#{}", t.from) : net::NameOf(t.from);
			switch (t.step) {
			case Trip::Step::kWaiting:
				{
					if (there && !t.force) {
						logger::info("doors: #{} went through {:08X}; we're there already", t.from, t.f.door);
						g_trip.reset();
						return;
					}
					if (!t.force && t.ranged) {
						const bool  same = SpaceOf(player) == SpaceOf(door);
						const float dist = same ? player->GetPosition().GetDistance(door->GetPosition()) : -1.0f;
						if (!W::WithinFollowRange(same, dist, FollowRange())) {
							RE::SendHUDMessage::ShowHUDMessage(std::format("{} went through {}", who, door->GetName() ? door->GetName() : "a door").c_str());
							logger::info("doors: #{} went through {:08X}; we're {} (range {:.0f}): not pulled", t.from, t.f.door, same ? std::format("{:.0f} from it", dist) : std::string("elsewhere"), FollowRange());
							{
								std::scoped_lock bl(g_behindLock);
								g_behind = Behind{ who, door->GetFormID(), door->GetPosition(), SpaceOf(to), SpaceOf(door), now };
							}
							g_trip.reset();
							return;
						}
					}
					if (!t.force && (!FollowOn() || OptedOut())) {
						logger::info("doors: #{} went through {:08X}; not following ({})", t.from, t.f.door, OptedOut() ? "we opted out" : "party.followDoors 0");
						g_trip.reset();
						return;
					}
					if (now - t.heard > std::chrono::minutes(10)) {
						logger::info("doors: #{}'s trip through {:08X} waited 10 min: dropped", t.from, t.f.door);
						g_trip.reset();
						return;
					}
					const auto busy = BusyNow(player);
					if (!W::Free(busy)) {
						if (!t.noted && !busy.loading) {
							t.noted = true;
							RE::SendHUDMessage::ShowHUDMessage(std::format("{} went {}. You'll follow when you're free.", who, inside ? "inside" : "outside").c_str());
							logger::info("doors: #{} went through {:08X}; we're {}: following once free", t.from, t.f.door, W::Why(busy));
						}
						return;
					}
					if (door->IsDisabled() || door->IsLocked()) {
						// (the party's story let them through: a door shut here is this game behind)
						logger::info("doors: {:08X} is {} here; #{} went through it: following anyway", t.f.door, door->IsDisabled() ? "disabled" : "locked", t.from);
					}
					// Where: a step further in from the arrival per slot, in the arrival's frame.
					const auto  off = W::FollowerOffset(Slot(t.from));
					const float rz = arrival.rotation.z;
					t.spot = arrival.position;
					t.spot.x += off.right * std::cos(rz) + off.forward * std::sin(rz);
					t.spot.y += -off.right * std::sin(rz) + off.forward * std::cos(rz);
					t.heading = rz;
					RE::SendHUDMessage::ShowHUDMessage(std::format("Following the party {}...", inside ? "inside" : "outside").c_str());
					Fade(true);
					t.step = Trip::Step::kFading, t.at = now;
					logger::info("doors: following #{} through {:08X} (slot {}): fading out", t.from, t.f.door, Slot(t.from));
					return;
				}
			case Trip::Step::kFading:
				if (now - t.at < std::chrono::milliseconds(550)) {
					return;
				}
				{
					const auto d = t.spot - to->GetPosition();
					Queue("ObjectReference.MoveTo", 0x14, { Form(t.f.arrival), Float(d.x), Float(d.y), Float(d.z), Bool(false) });
				}
				g_movedAt = now;
				t.step = Trip::Step::kMoving, t.at = now;
				return;
			case Trip::Step::kMoving:
				{
					const bool arrived = SpaceOf(player) == SpaceOf(to) && player->Is3DLoaded() && !RE::UI::GetSingleton()->IsMenuOpen(RE::LoadingMenu::MENU_NAME) &&
					                     player->GetPosition().GetDistance(t.spot) < 600.0f;
					if (!arrived && now - t.at < std::chrono::seconds(20)) {
						return;
					}
					if (arrived) {
						player->data.angle.z = t.heading;
					}
					g_movedAt = now;
					t.step = Trip::Step::kArriving, t.at = now;
					logger::info("doors: {} where {:08X} brings one in ({:.0f},{:.0f},{:.0f}); at ({:.0f},{:.0f},{:.0f})", arrived ? "arrived" : "not arrived in 20 s", t.f.door,
						t.spot.x, t.spot.y, t.spot.z, player->GetPositionX(), player->GetPositionY(), player->GetPositionZ());
					return;
				}
			case Trip::Step::kArriving:
				if (now - t.at < std::chrono::milliseconds(300)) {
					return;
				}
				Fade(false);
				++g_followed;
				g_trip = std::exchange(g_next, std::nullopt);
				return;
			}
		}

		void Inbox()
		{
			std::deque<sk::net::ModEvent> in;
			{
				std::scoped_lock l(g_lock);
				in.swap(g_inbox);
				if (g_newRun.Take()) {
					newrun::Dropped("doors", g_known.size() + g_wanted.size() + g_wantedLock.size() + (g_trip ? 1 : 0) + (g_next ? 1 : 0));
					g_known.clear(), g_wanted.clear(), g_pressed.clear(), g_wantedLock.clear(), g_sentAt.clear(), g_overruled.clear();
					g_trip.reset(), g_next.reset();  // (after the last party's lead)
					std::scoped_lock b(g_behindLock);
					g_behind.reset();
				}
			}
			for (auto& e : in) {
				if (e.name == W::kRejoin) {
					const auto f = W::FollowFromPayload(e.payload);
					if (!f || !RejoinOn()) {
						logger::info("doors: the server sent the party's last trip for a rejoin: {}", f ? "[Party] RejoinTravel 0, staying" : "unreadable");
						if (!f) {
							unresolved::Payload("world rejoin", e.payload);
						}
						continue;
					}
					// (a trip like the party's, not forced: skipped when we're there already, or opted out of following; the
					// leader's own steps after, Avatars.cpp Rejoin, put us beside them once we share their space)
					g_trip = Trip{ *f, e.sender, Clock::now() };
					g_trip->ranged = false;
					logger::info("doors: rejoining: the party's last trip was through {:08X} (out by {:08X}): following it", f->door, f->arrival);
					continue;
				}
				if (e.name == W::kFollow) {
					const auto f = W::FollowFromPayload(e.payload);
					if (!f) {
						unresolved::Payload("world follow", e.payload);
						continue;
					}
					// (the latest is where the party is now)
					auto& slot = g_trip && g_trip->step != Trip::Step::kWaiting ? g_next : g_trip;
					slot = Trip{ *f, e.sender, Clock::now() };
					logger::info("doors: #{} went through {:08X} (out by {:08X}){}", e.sender, f->door, f->arrival, &slot == &g_next ? ": next, after the one we're on" : "");
					continue;
				}
				const auto s = W::FromPayload(e.name, e.payload);
				if (!s) {
					if (W::IsState(e.name) && e.name != W::kSetOpen) {  // (SetOpen: Quests.cpp says it)
						unresolved::Payload("world state", std::format("{} {}", e.name, e.payload));
					}
					continue;
				}
				g_known[{ e.name, s->form }] = *s;
				// Our own, back from the server: news only if another's came in before it (two at one door at once:
				// every game ends with the server's order, the later one's), else it's what we have (or had a moment ago).
				const bool own = e.sender == net::MyId();
				bool       overruled = false;
				if (e.name != W::kSetOpen) {
					const auto key = std::make_pair(std::string(e.name), s->form);
					const auto at = g_sentAt.find(key);
					if (!own && at != g_sentAt.end() && Clock::now() - at->second < std::chrono::seconds(10)) {
						g_overruled.insert(key);  // (theirs came before ours came back: ours is the later, and every game ends with it)
					} else if (own) {
						g_sentAt.erase(key);
						overruled = g_overruled.erase(key) > 0;
					}
				}
				if (e.name != W::kSetOpen && (!own || overruled || g_wanted.contains(s->form))) {  // (Quests.cpp sets SetOpen)
					g_wanted[s->form] = Wanted{ e.name, *s, e.sender };
				}
			}
		}
	}

	void WantOpen(std::uint32_t a_serverForm, bool a_open)
	{
		auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(a_serverForm));
		auto* base = ref ? ref->GetBaseObject() : nullptr;
		if (!base || !base->Is(RE::FormType::Door) || IsLoadDoor(ref)) {
			return;
		}
		if (const auto it = g_wanted.find(a_serverForm); !sk::net::state::StoryWantIsNew(gates::Get().doorLedgerWins,
				it != g_wanted.end() && it->second.name == W::kDoor && it->second.s.a == (a_open ? 1 : 0), it != g_wanted.end() && it->second.parked)) {
			return;  // (r1126, DoorLedgerWins) it waits here already: this is our own SetOpen for it, run (Quests.cpp catches every one)
		}
		g_wanted[a_serverForm] = Wanted{ std::string(W::kDoor), { a_serverForm, a_open ? 1 : 0, -1 }, net::MyId() };  // (not the lock: the story's SetLockLevel, next in the same stage, sets that)
	}

	std::optional<std::pair<bool, double>> ToldOpenFor(std::uint32_t a_serverForm)
	{
		const auto it = g_wanted.find(a_serverForm);
		if (it == g_wanted.end() || it->second.name != W::kDoor || it->second.s.a == 2 || it->second.loadedAt == Clock::time_point{}) {
			return std::nullopt;
		}
		return std::pair{ it->second.s.a == 1, std::chrono::duration<double>(Clock::now() - it->second.loadedAt).count() };
	}

	std::optional<Puzzle> ReadPuzzle(RE::TESObjectREFR* a_ref)
	{
		const auto r = State(a_ref, false);
		if (!r || (r->name != W::kRotor && r->name != W::kSolved)) {
			return std::nullopt;
		}
		return Puzzle{ r->name == W::kRotor, r->s.a, r->settled };
	}

	void WantPuzzle(bool a_rotor, std::uint32_t a_serverForm, int a_value)
	{
		auto&      w = g_wanted[a_serverForm];
		auto       walk = a_rotor && w.name == W::kRotor ? w.walk : rotorrules::Walk{};  // (r1000: a try made a frame ago stays known)
		rotorrules::Retold(walk);
		w = Wanted{ std::string(a_rotor ? W::kRotor : W::kSolved), { a_serverForm, a_value, -1 }, net::MyId() };
		w.walk = walk;
	}

	void WantLockLevel(std::uint32_t a_serverForm, int a_level)
	{
		auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(a_serverForm));
		if (ref && ref->Is3DLoaded()) {
			g_wantedLock.erase(a_serverForm);  // loaded: the command itself sets it
			return;
		}
		g_wantedLock[a_serverForm] = WantedLock{ a_level, {} };
	}

	void Install()
	{
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESActivateEvent>(&g_activateSink);
			src->AddEventSink<RE::TESLockChangedEvent>(&g_lockSink);
		}
		logger::info("doors: shared doors, locks and puzzles; party travel through load doors {}", FollowOn() ? "on" : "off");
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
		if (a_event.ns != W::kWorldNs) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Update()
	{
		if (!net::Enabled()) {
			return;
		}
		Inbox();
		if (net::MyId() == 0) {
			return;
		}
		Tell();
		Apply();
		DetectTrip();
		Follow();
	}

	std::string BehindJson()
	{
		auto*            player = RE::PlayerCharacter::GetSingleton();
		std::scoped_lock bl(g_behindLock);
		if (g_behind && (Clock::now() - g_behind->at > std::chrono::minutes(10) || (player && SpaceOf(player) == g_behind->space))) {
			g_behind.reset();  // (old news, or we're through it: on the party's side)
		}
		if (!g_behind) {
			return "null";
		}
		std::string who;
		for (const char c : g_behind->who) {
			if (c != '"' && c != '\\' && static_cast<unsigned char>(c) >= 0x20) {
				who += c;
			}
		}
		// here: we're in the door's own space (it can be walked to); else we went somewhere else meanwhile
		const bool here = player && SpaceOf(player) == g_behind->doorSpace;
		return std::format("{{\"who\":\"{}\",\"door\":\"{:08X}\",\"pos\":[{:.1f},{:.1f},{:.1f}],\"space\":\"{:08X}\",\"here\":{},\"age\":{:.1f}}}", who, g_behind->door,
			g_behind->pos.x, g_behind->pos.y, g_behind->pos.z, g_behind->space, here, std::chrono::duration<double>(Clock::now() - g_behind->at).count());
	}

	std::string Summary()
	{
		return std::format("doors: {} watched, {} known, {} waiting to be set here; {} sent, {} set as told, {} given up, {} held for the next load; {} trips followed{}", g_watched.size(),
			g_known.size(), g_wanted.size(), g_sent, g_applied, g_gaveUp, g_parked, g_followed,
			g_trip ? std::format("; following #{} through {:08X}", g_trip->from, g_trip->f.door) : "");
	}

	void GoTo(std::uint32_t a_door, std::uint32_t a_arrival)
	{
		Trip trip{ W::Follow{ a_door, a_arrival }, 0, Clock::now() };
		trip.force = true;
		g_trip = trip;
		g_next.reset();
		logger::info("doors: respawn through {:08X} (out by {:08X})", a_door, a_arrival);
	}

	void FollowNow(std::uint32_t a_door)
	{
		if (auto* door = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_door); door && IsLoadDoor(door)) {
			SendFollow(door, "!follow");
		} else {
			logger::warn("doors: {:08X} isn't a load door here", a_door);
		}
	}
}
