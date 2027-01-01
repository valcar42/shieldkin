#include "Quests.h"
#include "MainThread.h"
#include "MoveRules.h"
#include "SafeMove.h"
#include "CommandBudget.h"
#include "Coop.h"
#include "Npcs.h"
#include "StatePipe.h"

#include "Net.h"
#include "OpenOnAttachRules.h"
#include "PhantomRules.h"
#include "PuppetRules.h"
#include "QuestStartRules.h"
#include "Replica.h"
#include "RideSeatRules.h"
#include "ScriptArgs.h"
#include "ShowRules.h"
#include "SetupRules.h"
#include "SideDoorRules.h"
#include "StoryScriptRules.h"
#include "ServerMadeRules.h"
#include "WireWords.h"
#include "Spawns.h"
#include "Avatars.h"
#include "BrawlBodies.h"
#include "ComingRules.h"
#include "KnockHoldRules.h"
#include "Doors.h"
#include "Gates.h"
#include "Grants.h"
#include "HoldWords.h"
#include "InnWallRules.h"
#include "NewRun.h"
#include "Story.h"
#include "Talk.h"
#include "Tune.h"
#include "Watchdog.h"
#include "Unresolved.h"

#include "sk/net/Delivery.h"
#include "sk/net/StageRule.h"

#include <algorithm>
#include <cctype>
#include <atomic>
#include <cmath>
#include <deque>
#include <mutex>
#include <optional>
#include <sstream>
#include <array>
#include <map>
#include <set>
#include <utility>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::quests
{
	namespace
	{
		using sk::net::CmdArg;
		using sk::net::EngineCmd;

		std::atomic<bool>                                    g_serverRuns{ false };  // the server said so at join
		std::atomic<bool>                                    g_hostPuppetSaid{ false };  // the server's caps said `host_puppet` (round 331)
		std::atomic<bool>                                    g_seatMarkersSaid{ false };  // (r1032) the server's caps said `seat_markers`
		std::atomic<bool>                                    g_worldStrictSaid{ false };  // the server's caps said `world_strict` (r513, PuppetRules.h)
		std::atomic<int>                                     g_hostDropped{ 0 };
		std::atomic<bool>                                    g_inGame{ false };      // a game is in progress (not the boot or menu)
		std::mutex                                           g_lock;
		std::deque<EngineCmd>                                g_cmds;    // from the net thread, in order
		newrun::Owed g_newRun;  // (under g_lock; r1097)
		std::deque<std::pair<std::uint32_t, std::uint16_t>> g_stages;  // the server's stages to apply
		std::set<std::uint32_t>                              g_serverSet;  // quests (server numbering) the server set a stage of (ServerSetStageOf)
		std::set<std::uint32_t>                              g_serverStarted;  // (r886) quests (server numbering) the server's own command starts here: Quest.Start, SetStage
		std::set<std::uint32_t>                              g_eventQuests;    // (r1033) of those, the ones known only by this server's ShieldKin.EventQuest
		// The server's stages being applied here, and when: their stage events aren't requests to send back. A stage
		// that starts its quest is set once the quest has started, frames later (m6d: MQ101DragonAttack 10 came back
		// to the server as this game's own), so each is kept a while.
		std::map<std::pair<std::uint32_t, std::uint16_t>, std::chrono::steady_clock::time_point> g_applying;
		std::uint64_t                                        g_run = 0, g_failed = 0, g_dropped = 0, g_applied = 0, g_varsSkipped = 0, g_notHere = 0;
		std::map<std::string, std::uint64_t>                 g_failedBy;

		// (HoldOrders, docs/design/delivery.md) commands whose target isn't in this game's memory yet (a non-persistent reference in a
		// cell not loaded here): held, run when it appears, instead of failing for good. Bounded: 1024, 10 min, 16 tried per frame.
		sk::net::delivery::Holder<EngineCmd>                 g_absent(1024, 1.0);
		std::uint64_t                                        g_absentHeld = 0;
		double                                               Seconds() { return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count(); }
		// Commands about one state of a reference replace each other (the latest Enable/Disable, Lock, SetOpen, Kill/Resurrect wins);
		// anything else is its own (keyed by its sequence number).
		std::string_view Family(std::string_view a_native)
		{
			const auto has = [&](std::string_view w) { return a_native.find(w) != std::string_view::npos; };
			return has("Enable") || has("Disable") ? "able" : has("Lock") ? "lock" : has("SetOpen") ? "open" : has("Kill") || has("Resurrect") ? "life" : "";
		}
		std::uint64_t AbsentKey(const EngineCmd& a_c)
		{
			const auto fam = Family(a_c.native);
			return fam.empty() ? sk::net::delivery::Fnv1a(a_c.native, (static_cast<std::uint64_t>(a_c.target) << 32) | a_c.seq) : sk::net::delivery::FactKey(fam, a_c.target);
		}

		// The target is in this game to run a script method on: its form is in memory and, for a reference, its cell is attached (a
		// reference of a cell not loaded has a form but no script object to dispatch on: nav-trap-hall-full's server `disable` of the hall's
		// draugr reached the games while they were still outside, failed with "not dispatched", and was dropped for good, batch-1117-0711).
		bool HereToRun(RE::FormID a_target)
		{
			auto* form = RE::TESForm::LookupByID(a_target);
			if (!form) {
				return false;
			}
			auto* ref = form->As<RE::TESObjectREFR>();
			if (!ref) {
				return true;
			}
			auto* cell = ref->GetParentCell();
			return ref->Is3DLoaded() || (cell && cell->IsAttached());
		}

		// (mq-run round 372, [Experimental] OpenOnAttach, OpenOnAttachRules.h) the server's latest word on each two-state activator (server
		// form id -> open), kept after the want is shown ("as told"), with the reference's arrivals here. Looked up by id every frame, never a
		// pointer kept. Bounded: kTwoFactsMax. A leaf lock: nothing is called while it is held but the engine's readers.
		struct TwoFact
		{
			bool                           open{};
			shieldkin::openattach::Track   track;
		};
		constexpr std::size_t             kTwoFactsMax = 4096;
		std::mutex                        g_twoFactLock;
		std::map<std::uint32_t, TwoFact>  g_twoFact;  // under g_twoFactLock
		void NoteTwoFact(std::uint32_t a_serverForm, bool a_open)
		{
			if (!gates::Get().openOnAttach) {
				return;
			}
			std::scoped_lock l(g_twoFactLock);
			if (const auto it = g_twoFact.find(a_serverForm); it != g_twoFact.end()) {
				it->second.open = a_open;
			} else if (g_twoFact.size() < kTwoFactsMax) {
				g_twoFact[a_serverForm].open = a_open;
			}
		}
		std::optional<bool> TwoFactOf(std::uint32_t a_serverForm)
		{
			std::scoped_lock l(g_twoFactLock);
			const auto       it = g_twoFact.find(a_serverForm);
			return it == g_twoFact.end() ? std::nullopt : std::optional<bool>(it->second.open);
		}

		// The seat the server gave us on a vehicle (slot 2+): held relative to the vehicle every frame.
		struct Seat
		{
			RE::FormID vehicle{};
			float      x{}, y{}, z{}, yaw{};
		};
		std::optional<Seat> g_seat;
		// (mq-run round 392, RideSeatRules.h) the vehicle the story last put our player on (`Actor.SetVehicle` on the player: every slot,
		// the first one's engine seat included), when, and the last `ride-seat:` line's time
		RE::FormID g_rideVehicle{ 0 };
		double     g_rideSince{ 0.0 }, g_rideLogAt{ 0.0 };
		// (r860, [Experimental] RideOwnFirstSeat) a far seat reached under a fade: under way, since when, and when the last one ended
		bool       g_seatJump{ false };
		double     g_seatJumpAt{ 0.0 }, g_seatJumpDone{ -1e9 };
		// (r1121, [Experimental] RideSeatJumpOnce) where HoldSeat last put our player on the server's cart; none: not held on it now
		std::optional<shieldkin::rideseat::V3> g_seatWrote;

		// A spot next to a marker the script moved "the player" to: applied once we've arrived there.
		struct Nudge
		{
			RE::FormID                            marker{};
			RE::NiPoint3                          delta;
			std::chrono::steady_clock::time_point until;
		};
		std::optional<Nudge> g_nudge;
		RE::FormID           g_lastMoveMarker = 0;

		// A server stage of a quest that isn't running here: setting it starts the quest, which can fail (its aliases
		// don't fill: m6d's MQ101DragonAttack 5 in both extras' games, so none of its stage-5 world ran there for 210 s
		// until stage 10 started it). Set again every few seconds until it runs; what blocks it is logged once.
		struct Starting
		{
			std::uint32_t                         quest{};  // server numbering
			std::uint16_t                         stage{};
			int                                   tries{ 0 };
			std::chrono::steady_clock::time_point next;
			bool                                  relaxed{ false };  // (QuestStartRelax) its blocking aliases made optional here
			std::vector<RE::BGSBaseAlias*>        madeOptional;      // the ones whose optional bit we set (put back once it runs)
		};
		std::map<RE::FormID, Starting> g_starting;  // local quest -> its latest stage from the server

		// (CommonLib's IsRunning is true of a stopped quest too: "not stopping, nothing to promote".)
		bool Runs(RE::TESQuest* a_quest) { return sk::net::stage::Running(a_quest->IsEnabled(), a_quest->IsStarting(), a_quest->IsStopping()); }

		bool StartsWithI(std::string_view a, std::string_view b)
		{
			return a.size() >= b.size() && std::equal(b.begin(), b.end(), a.begin(), [](char x, char y) { return std::tolower(x) == std::tolower(y); });
		}

		bool EqualsI(std::string_view a, std::string_view b) { return a.size() == b.size() && StartsWithI(a, b); }

		// Runtime-built Papyrus arguments (objects packed with their own form type, as the natives expect).
		class Args : public RE::BSScript::IFunctionArguments
		{
		public:
			Args(const std::vector<CmdArg>& a_args, std::string a_method) :
				_args(a_args), _method(std::move(a_method)) {}

			bool operator()(RE::BSScrapArray<RE::BSScript::Variable>& a_dst) const override
			{
				a_dst.resize(static_cast<std::uint32_t>(_args.size()));
				for (std::size_t k = 0; k < _args.size(); ++k) {
					const auto& a = _args[k];
					auto&       v = a_dst[static_cast<std::uint32_t>(k)];
					switch (a.kind) {
					case CmdArg::Kind::kInt: v.SetSInt(a.i); break;
					case CmdArg::Kind::kFloat: v.SetFloat(a.f); break;
					case CmdArg::Kind::kBool: v.SetBool(a.i != 0); break;
					case CmdArg::Kind::kString: v.SetString(a.str); break;
					case CmdArg::Kind::kForm:
						script::PackForm(v, a.form, script::ParamType(_method, k, a.str), gates::Get().scriptArgTypes);  // (r994)
						break;
					default: v.SetNone();
					}
				}
				return true;
			}

		private:
			std::vector<CmdArg> _args;
			std::string         _method;
		};

		RE::TESObjectREFR* Ref(RE::FormID a_id)
		{
			if (a_id == 0x14) {
				return RE::PlayerCharacter::GetSingleton();
			}
			return RE::TESForm::LookupByID<RE::TESObjectREFR>(a_id);
		}

		float Arg(const EngineCmd& c, std::size_t k)
		{
			return k < c.args.size() ? (c.args[k].kind == CmdArg::Kind::kFloat ? c.args[k].f : static_cast<float>(c.args[k].i)) : 0.0f;
		}

		RE::FormID FormArg(const EngineCmd& c, std::size_t k)
		{
			return k < c.args.size() && c.args[k].kind == CmdArg::Kind::kForm ? c.args[k].form : 0;
		}

		std::string ArgsText(const EngineCmd& c)
		{
			std::string out;
			for (const auto& a : c.args) {
				out += out.empty() ? "" : " ";
				switch (a.kind) {
				case CmdArg::Kind::kInt: out += std::to_string(a.i); break;
				case CmdArg::Kind::kFloat: out += std::format("{:.1f}", a.f); break;
				case CmdArg::Kind::kBool: out += a.i ? "true" : "false"; break;
				case CmdArg::Kind::kString: out += "'" + a.str + "'"; break;
				case CmdArg::Kind::kForm: out += std::format("<{:08X}>", a.form); break;
				default: out += "none";
				}
			}
			return out;
		}

		// Commands that change what the player can do (controls, restraint, vehicles, AI): each is logged as it
		// runs here, and the controls' state after it.
		bool AboutControls(const std::string& a_native)
		{
			for (const auto* k : { "PlayerControls", "SetRestrained", "SetVehicle", "PlayerQuickExitCart", "SetDontMove", "EnableAI", "SetPlayerAIDriven",
					 "SetHudCartMode", "ForceThirdPerson", "PlayerFollowActor", "PlayerAttachToActor" }) {
				if (a_native.find(k) != std::string::npos) {
					return true;
				}
			}
			return false;
		}
		std::string g_effectOf;  // the last such command, whose effect is logged once it finished

		std::vector<std::string> g_serverPlugins;  // the server's load order (from the net thread)
		bool                     g_mapped = false;
		std::array<std::int16_t, 256> g_toLocal{}, g_toServer{};  // high byte -> high byte (-1: not loaded there)

		void BuildMap()
		{
			std::vector<std::string> plugins;
			{
				std::scoped_lock l(g_lock);
				if (g_mapped || g_serverPlugins.empty()) {
					return;
				}
				plugins = g_serverPlugins;
				g_mapped = true;
			}
			g_toLocal.fill(-1);
			g_toServer.fill(-1);
			auto*       dh = RE::TESDataHandler::GetSingleton();
			std::string missing;
			for (std::size_t k = 0; k < plugins.size() && k < 0xFE; ++k) {
				const auto* file = dh ? dh->LookupModByName(plugins[k]) : nullptr;
				if (file && file->compileIndex != 0xFF) {
					g_toLocal[k] = static_cast<std::int16_t>(file->compileIndex);
					g_toServer[file->compileIndex] = static_cast<std::int16_t>(k);
				} else {
					missing += plugins[k] + " ";
				}
			}
			logger::info("quests: server load order mapped ({} plugins){}", plugins.size(), missing.empty() ? "" : "; not in this game: " + missing);
		}

		std::uint32_t Map(const std::array<std::int16_t, 256>& a_map, std::uint32_t a_form)
		{
			const auto idx = a_form >> 24;
			if (!g_mapped || a_form == 0 || idx == 0xFF || idx == 0xFE || idx == 0xFD) {
				return a_form;  // no map yet, none, or made at runtime (r1014: the server's own FD too) / light
			}
			return a_map[idx] < 0 ? 0 : (static_cast<std::uint32_t>(a_map[idx]) << 24) | (a_form & 0xFFFFFF);
		}

		// Commands run one after another, each finishing first (a latent native such as MoveTo included), in
		// the order the script made them, as the script itself would have.
		// Story choices: (quest, fragment function lower-case) -> its stage; stages the server has set.
		std::map<std::pair<std::uint32_t, std::string>, std::uint16_t> g_decisionFragments;
		std::set<std::pair<std::uint32_t, std::uint16_t>>              g_chosen;

		std::atomic<bool>                     g_busy{ false };
		std::atomic<int>                      g_sceneFragments{ 0 };

		// ---- (mq-run round 307, [Experimental] ServerScenes) the scenes the server plays (`shieldkin.scene playing`, server scenestream.rs) --
		// Net thread writes, the main thread and the VM read: under g_sceneLock (never taken with g_lock held by a waiter of it).
		std::mutex                                                g_sceneLock;
		bool                                                      g_sceneHeard = false;  // a line heard: this server streams scenes
		std::optional<std::uint32_t>                              g_sceneSeq;
		std::map<std::uint32_t, std::pair<std::uint32_t, int>>    g_serverScenes;  // scene (server ids) -> (quest, phase)
		// main thread only (SceneGuard)
		std::map<RE::FormID, std::vector<RE::FormID>>              g_questScenes;  // local quest -> its local scenes (built once)
		bool                                                      g_questScenesBuilt = false;
		std::map<RE::FormID, std::chrono::steady_clock::time_point> g_scenePlayingSince, g_sceneStopAt;
		std::chrono::steady_clock::time_point                     g_sceneGuardAt{};
		std::atomic<int>                                          g_sceneStops{ 0 }, g_sceneFragsDropped{ 0 }, g_packageFragments{ 0 }, g_packageFragsDropped{ 0 },
		                                                          g_stageFragments{ 0 };  // (r482: the gym pairs each fragment line with its drop)

		// A quest (server numbering) the server runs: it set a stage of it, or its stage ledger has it.
		bool QuestServers(std::uint32_t a_serverQuest, const std::map<std::uint32_t, std::uint16_t>& a_ledger)
		{
			if (a_ledger.contains(a_serverQuest)) {
				return true;
			}
			std::scoped_lock l(g_lock);
			return g_serverSet.contains(a_serverQuest);
		}

		// The scene of a scene fragment's class (SF_<editor id>_<form id, 8 hex>: the form id as the editor wrote it, the server's numbering).
		std::uint32_t SceneOfFragmentClass(std::string_view a_class)
		{
			if (a_class.size() < 12 || a_class[a_class.size() - 9] != '_') {
				return 0;
			}
			const std::string hex(a_class.substr(a_class.size() - 8));
			return static_cast<std::uint32_t>(std::strtoul(hex.c_str(), nullptr, 16));
		}
		std::chrono::steady_clock::time_point g_busySince;
		std::deque<EngineCmd>                 g_pending;
		// A game loaded from a save older than the server's story (a relaunched player on the run's checkpoint save:
		// m7n, Bjorn #4 came back with MQ101 at 800 while the ledger had 1000 for the rest of the run): 5 s into the
		// world, each quest's stage per the authority that this game hasn't run is set here the server's way (its
		// fragments ran there). Stages only: the world commands that came with them (enable/disable...) are not replayed.
		std::atomic<bool>                     g_caughtUp{ false };
		std::chrono::steady_clock::time_point g_inWorldSince{};
		std::string                           g_running;  // the command run last (the one g_busy waits on), as text
		// ---- (mq-run round 327, [Experimental] CommandBudget; the rule and its reasons: CommandBudget.h) -------------------------------
		// Main thread only, but g_fin: a call's callback comes on the VM's thread and only leaves its id there.
		struct FlightInfo
		{
			std::string text;    // the command, for the watchdog's line
			std::string effect;  // a controls command: the state is logged when it has finished
			RE::FormID  heldFor{ 0 };  // (r1052, HoldIsOurs) the character the mind guards hold until this call has ended
		};
		shieldkin::cmdq::Lane                g_lane;      // the world queue's calls in flight
		shieldkin::cmdq::Lane                g_lockLane;  // the player locks' calls in flight (key: the thing locked)
		shieldkin::cmdq::Locks<EngineCmd>    g_locks;     // player locks waiting for an older one of the same thing
		shieldkin::cmdq::Backlog             g_backlog;
		std::map<std::uint64_t, FlightInfo>  g_flightInfo;
		std::map<std::uint64_t, std::pair<std::string, double>> g_overdue;  // (r985) given up by the watchdog: the command and when it was sent, for the line if it ends after all
		std::uint64_t                        g_flightId = 0;
		std::uint64_t                        g_trackId = 0;  // set around Run: Dispatch's callback reports this id and leaves g_busy alone
		bool                                 g_trackSent = false;
		RE::FormID                           g_trackHeld = 0;  // (r1052) Run's word ends the hold inside the engine: held until the call ended (FlightInfo::heldFor)
		std::mutex                           g_finLock;
		std::vector<std::uint64_t>           g_fin;
		// would shut a way in our player still needs (ShutsOurWay), or change the world where the party is while our
		// player is behind (Ahead: held until our player gets to where the party was, `at`)
		struct Held
		{
			EngineCmd                   c;
			std::optional<RE::NiPoint3> at;
			RE::FormID                  cell{ 0 };
		};
		std::vector<Held> g_held;

		class Done : public RE::BSScript::IStackCallbackFunctor
		{
		public:
			void operator()(RE::BSScript::Variable) override { g_busy = false; }
			void SetObject(const RE::BSTSmartPointer<RE::BSScript::Object>&) override {}
		};
		// (CommandBudget) a tracked call's callback: its id only, by value (nothing of the game's is kept).
		class Fin : public RE::BSScript::IStackCallbackFunctor
		{
		public:
			explicit Fin(std::uint64_t a_id) :
				id(a_id) {}
			void operator()(RE::BSScript::Variable) override
			{
				std::scoped_lock l(g_finLock);
				g_fin.push_back(id);
			}
			void SetObject(const RE::BSTSmartPointer<RE::BSScript::Object>&) override {}

		private:
			std::uint64_t id;
		};

		// The world host's game runs stage fragments itself, and a stage's log entries are chosen by conditions that
		// earlier fragments set up: MQ101 250's Hadvar or Ralof entry needs the quest's FactionPath, which 210's
		// fragment sets. The server's 210, 200, 250 used to be set here in one frame, all three SetStage calls queued
		// before Fragment_21 ran, so 250 found FactionPath 0 and ran neither entry (m6m, m6n: KeepIntroSceneA never
		// started, the trophy room's prisoners never enabled, Ralof never disabled in the host's game; Hadvar stood
		// waiting and MQ101 stalled). So in the world host's game the server's stages of one quest are set one at a
		// time, kStageGap apart (a fragment runs within a few VM frames), and one its own fragments have set by then
		// is left alone (Fragment_21 sets 200 itself, and 200's sets 250). (Waiting on the fragments' own callbacks
		// instead hung the host's game at the start in m6o.)
		constexpr auto                                                 kStageGap = std::chrono::milliseconds(500);
		std::deque<std::pair<std::uint32_t, std::uint16_t>>            g_stageQueue;  // the server's stages still to set here
		std::map<std::uint32_t, std::chrono::steady_clock::time_point> g_stageSetAt;  // quest -> when we last set one of its stages

		bool StageDone(RE::TESQuest* a_quest, std::uint16_t a_stage)
		{
			if (a_quest->executedStages) {
				for (const auto& st : *a_quest->executedStages) {
					if (st.data.index == a_stage) {
						return true;
					}
				}
			}
			return false;
		}

		// The VM handle of a command's object: a quest alias (this game's own alias object), the player, or a form.
		RE::VMHandle HandleOf(RE::FormID a_target, std::int16_t a_alias)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			auto* policy = vm ? vm->GetObjectHandlePolicy() : nullptr;
			if (!policy) {
				return 0;
			}
			if (a_alias >= 0) {
				auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(a_target);
				for (std::uint32_t k = 0; quest && k < quest->aliases.size(); ++k) {
					if (auto* a = quest->aliases[k]; a && a->aliasID == static_cast<std::uint32_t>(a_alias)) {
						return policy->GetHandleForObject(a->GetVMTypeID(), a);
					}
				}
				return 0;
			}
			RE::TESForm* form = a_target == 0x14 ? RE::PlayerCharacter::GetSingleton() : RE::TESForm::LookupByID(a_target);
			return form ? policy->GetHandleForObject(static_cast<RE::VMTypeID>(form->GetFormType()), form) : 0;
		}

		void Assign(RE::BSScript::Variable& v, const CmdArg& a)
		{
			switch (a.kind) {
			case CmdArg::Kind::kInt: v.SetSInt(a.i); break;
			case CmdArg::Kind::kFloat: v.SetFloat(a.f); break;
			case CmdArg::Kind::kBool: v.SetBool(a.i != 0); break;
			case CmdArg::Kind::kString: v.SetString(a.str); break;
			case CmdArg::Kind::kForm:
				script::PackForm(v, a.form, a.str, gates::Get().scriptArgTypes);  // (r994: as the server's variable is typed)
				break;
			default: v.SetNone();
			}
		}

		// The server holds a quest's created-alias actor (ShieldKin.ServerHolds <netId>, target the quest, alias the alias): it made that
		// actor under its own NetId and fights it (server main.rs `story_foe`); this game shows the server's spawn as a puppet, so its own
		// engine's copy (made by the quest's ALCO, an FF-range form no other game has) is put away. Its story scripts run on the server.
		// (mq-run round 37: MQ101's trophy room prisoners, aliases 152 / 170: three games each fought their own copies, and no copy's death
		// ever reached the ledger, so 280 never came.)
		// A fact (round 38): the server replays it to a late joiner and on resume, and this game keeps it: an alias that is empty now (the
		// quest not started here yet, the save behind) or a copy its own scripts enable again is put away when it shows (`KeepHolds`, once a
		// second). Where the copy stood is told once (`heldat`): the server's spawn takes over there while it is fresh and near (no pop).
		struct Hold
		{
			RE::FormID    quest{};
			std::int32_t  alias{};
			std::uint32_t netId{};
			RE::FormID    putAway{};  // our copy last put away (0: none yet); told once
		};
		std::vector<Hold>                     g_holds;
		std::chrono::steady_clock::time_point g_holdsNext{};

		RE::TESObjectREFR* AliasRef(RE::FormID a_quest, std::int32_t a_alias)
		{
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(a_quest);
			for (std::uint32_t k = 0; quest && k < quest->aliases.size(); ++k) {
				if (auto* a = quest->aliases[k]; a && a->aliasID == static_cast<std::uint32_t>(a_alias) && a->GetTypeString() == "Ref") {
					return static_cast<RE::BGSRefAlias*>(a)->GetReference();
				}
			}
			return nullptr;
		}

		// Puts our engine's copy of a held alias away when it is there and shown; true when the alias has it (put away now or before).
		bool ApplyHold(Hold& h)
		{
			auto* ref = AliasRef(h.quest, h.alias);
			if (!ref || spawns::IsNetworked(ref)) {
				return false;
			}
			if (ref->IsDisabled()) {
				return true;
			}
			const auto at = ref->GetPosition();
			if (auto* a = ref->As<RE::Actor>()) {
				a->StopCombat();
			}
			const bool was = spawns::EndAdoption(ref);  // (r1126: before it is disabled, so no reader finds it as the character's body)
			ref->Disable();
			logger::info("quests: the server holds {:08X} alias {} as {:08X}: our engine's copy {:08X} put away at ({:.0f},{:.0f},{:.0f}) (the server's spawn is shown){}",
				h.quest, h.alias, h.netId, ref->GetFormID(), at.x, at.y, at.z, was ? "; it was adopted as the server's: no longer (HoldEndsAdoption)" : "");
			if (h.putAway != ref->GetFormID()) {
				h.putAway = ref->GetFormID();
				const auto p = std::format("{:08X} {:08X} {:.1f} {:.1f} {:.1f}", h.netId, ToServer(replica::SpaceOf(ref)), at.x, at.y, at.z);
				net::SendReliable(sk::net::Encode(sk::net::ModEvent{ net::MyId(), sk::net::kBroadcast, "shieldkin.coop", "heldat", p }));
			}
			return true;
		}

		void ServerHolds(const EngineCmd& c)
		{
			++g_run;
			const auto netId = c.args.empty() ? 0u : static_cast<std::uint32_t>(c.args[0].i);
			if (!gates::Get().storyFoesServer) {
				logger::info("quests: the server holds {:08X} alias {} as {:08X}; our copy kept (StoryFoesServer=0)", c.target, c.alias, netId);
				return;
			}
			auto it = std::find_if(g_holds.begin(), g_holds.end(), [&](const Hold& h) { return h.quest == c.target && h.alias == c.alias; });
			if (it == g_holds.end()) {
				g_holds.push_back({ c.target, c.alias, netId, 0 });
				it = std::prev(g_holds.end());
			}
			it->netId = netId;
			if (!ApplyHold(*it)) {
				logger::info("quests: the server holds {:08X} alias {} as {:08X}; this game's alias has no copy of its own yet: held until it has", c.target, c.alias, netId);
			}
		}

		// Once a second: every held alias's copy stays put away (a late fill, the game's own script enabling it again).
		void KeepHolds()
		{
			const auto now = std::chrono::steady_clock::now();
			if (g_holds.empty() || now < g_holdsNext) {
				return;
			}
			g_holdsNext = now + std::chrono::seconds(1);
			for (auto& h : g_holds) {
				ApplyHold(h);
			}
		}

		// MQ105's push trial while the server holds it (PhantomRules.h, `[Experimental] ServerPhantomsOnly`; mq-run round 59): a phantom
		// this game's own engine summoned (a Greybeard whose AI runs here casts his package's summon) is put away, so this screen shows only
		// the server's phantoms, as every other screen does. Once a second, the loaded actors only.
		struct OwnPhantom
		{
			std::chrono::steady_clock::time_point seen{};
			bool                                  putAway{};
		};
		std::map<RE::FormID, OwnPhantom>      g_ownPhantoms;
		std::chrono::steady_clock::time_point g_phantomsNext{};

		void KeepPhantoms()
		{
			const auto now = std::chrono::steady_clock::now();
			if (now < g_phantomsNext) {
				return;
			}
			g_phantomsNext = now + std::chrono::seconds(1);
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!lists) {
				return;
			}
			const bool gate = gates::Get().serverPhantomsOnly;
			const bool runs = ServerRuns();
			const bool holds = spawns::ServerHoldsPhantoms();
			for (auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				auto* base = a ? a->GetBaseObject() : nullptr;
				if (!a || !base || base->GetFormID() != phantoms::kPhantomBase || spawns::IsNetworked(a)) {
					continue;  // not a phantom, or the server's own (a networked spawn here)
				}
				auto&      own = g_ownPhantoms[a->GetFormID()];
				const bool first = own.seen == std::chrono::steady_clock::time_point{};
				if (first) {
					own.seen = now;
				}
				const float age = std::chrono::duration<float>(now - own.seen).count();
				const auto  fate = phantoms::Decide(gate, runs, holds, age, own.putAway);
				const auto  at = a->GetPosition();
				if (phantoms::Hidden(fate) && !a->IsDisabled()) {
					a->StopCombat();
					a->Disable();
					logger::info("quests: our engine's own phantom {:08X} (base {:08X}) put away at ({:.0f},{:.0f},{:.0f}): {} (ServerPhantomsOnly)", a->GetFormID(),
						phantoms::kPhantomBase, at.x, at.y, at.z,
						fate == phantoms::Fate::PutAway ? "the server holds the trial, its phantom is shown" : "held back for the server's phantom");
					own.putAway = true;
				} else if (fate == phantoms::Fate::Restore && own.putAway) {
					a->Enable(false);
					own.putAway = false;
					logger::info("quests: our engine's own phantom {:08X} shown again: no server phantom came in {:.0f} s (the game's own trial)", a->GetFormID(),
						phantoms::kWaitSeconds);
				}
			}
		}

		// A quest (or alias) script's variable, as the server's copy of the script has it.
		bool SetVar(const EngineCmd& c)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			if (!vm || c.args.size() < 3) {
				return false;
			}
			const auto handle = HandleOf(c.target, c.alias);
			RE::BSTSmartPointer<RE::BSScript::Object> object;
			if (!handle || !vm->FindBoundObject(handle, c.args[0].str.c_str(), object) || !object) {
				return false;  // this game hasn't made that script's object (yet): nothing reads it here
			}
			auto* v = object->GetVariable(c.args[1].str);
			if (!v) {
				return false;
			}
			Assign(*v, c.args[2]);
			return true;
		}

		// The same native in this game's VM: global natives as static calls, the rest on their object.
		bool Dispatch(const std::string& a_class, const std::string& a_method, RE::FormID a_target, const std::vector<CmdArg>& a_args, std::int16_t a_alias = -1)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			if (!vm) {
				return false;
			}
			Args                                                   args(a_args, a_method);
			const std::uint64_t                                      track = g_trackId;  // (CommandBudget) 0: the one-at-a-time wait, as before
			RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> none;
			if (track) {
				none = RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor>(new Fin(track));
			} else {
				none = RE::make_smart<Done>();
				g_busy = true;
				g_busySince = std::chrono::steady_clock::now();
			}
			if (a_target == 0) {
				const bool sent = vm->DispatchStaticCall(a_class, a_method, &args, none);
				if (track) {
					g_trackSent = sent;
				} else {
					g_busy = g_busy && sent;
				}
				return sent;
			}
			// The object the call runs on, made the way the VM makes it when a script passes the reference
			// around (PackHandle: the form's own native type, e.g. Actor for an actor), never a class of ours.
			RE::BSScript::Variable self;
			const void*            raw = nullptr;
			RE::VMTypeID           type = 0;
			if (a_alias >= 0) {
				auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(a_target);
				for (std::uint32_t k = 0; quest && k < quest->aliases.size(); ++k) {
					if (auto* a = quest->aliases[k]; a && a->aliasID == static_cast<std::uint32_t>(a_alias)) {
						raw = a, type = a->GetVMTypeID();
					}
				}
			} else if (RE::TESForm* form = a_target == 0x14 ? RE::PlayerCharacter::GetSingleton() : RE::TESForm::LookupByID(a_target)) {
				raw = form, type = static_cast<RE::VMTypeID>(form->GetFormType());
			}
			if (raw) {
				RE::BSScript::PackHandle(&self, raw, type);
			}
			auto       object = self.GetObject();
			const bool ok = object && vm->DispatchMethodCall(object, a_method, &args, none);
			if (track) {
				g_trackSent = ok;
			} else {
				g_busy = g_busy && ok;
			}
			if (!ok) {
				logger::warn("quests: {}.{} on {:08X} (alias {}) not dispatched", a_class, a_method, a_target, a_alias);
			}
			return ok;
		}

		// A reference's Enable / Disable by the engine itself when the VM has no object for it: a placed actor with no script bound (the trap
		// hall's draugr: "ObjectReference.Disable on 0006F855 not dispatched", couldn't run, batch-1117-0904). The same calls StatePipe makes.
		// Any reference in memory, its cell loaded or not (the engine keeps the flag; HoldOrders is off by default, so a held path alone dropped
		// it in the guests' games while they walked in, batch-1117-1032).
		bool Direct(const EngineCmd& c)
		{
			if (c.alias >= 0 || !c.target || c.target == 0x14) {
				return false;
			}
			auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(c.target);
			if (!ref) {
				return false;
			}
			if (EqualsI(c.native, "ObjectReference.Disable") || EqualsI(c.native, "ObjectReference.DisableNoWait")) {
				ref->Disable();
				return true;
			}
			if (EqualsI(c.native, "ObjectReference.Enable") || EqualsI(c.native, "ObjectReference.EnableNoWait")) {
				npcs::ShowHeld(ref, "the story's enable");  // (r1034)
				return true;
			}
			return false;
		}

		// SE/AE run the VR build's scripts here (the server's game data is VR's): the VR-only natives become
		// their flat equivalents. Returns true if handled.
		bool Flat(const std::string& a_native, const EngineCmd& c)
		{
			if (REL::Module::IsVR()) {
				return false;
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (EqualsI(a_native, "Game.PlayerDelayedMoveTo") || EqualsI(a_native, "Game.PlayerMoveToFacing")) {
				if (auto* marker = Ref(FormArg(c, 0))) {
					player->MoveTo(marker);
				}
				return true;
			}
			if (EqualsI(a_native, "Game.VRFadeOutGame")) {
				return Dispatch("Game", "FadeOutGame", 0, c.args);
			}
			if (EqualsI(a_native, "Game.PlayerQuickExitCart")) {
				std::vector<CmdArg> none(1);
				return Dispatch("Actor", "SetVehicle", 0x14, none);
			}
			return EqualsI(a_native, "Game.PlayerAllowUpdateHmd") || EqualsI(a_native, "Game.PlayerAttachToActor") || EqualsI(a_native, "Game.PlayerFollowActor");
		}

		// Whether an enable/disable would shut a load door near our player: the ref itself, or its enable-state
		// children (opposite ones when it's enabled). The story assumes one player, already through: in co-op the
		// first one in shuts the others out (m6f: DragonAttack 200 enables PostCGMajorClutter, whose opposite children
		// are both of Helgen Keep's walk-in passages, while two of the party were still outside). Such a command waits
		// in this game until its player has gone through or away. ("Away" is a town's width: m6m, Bjorn by the inn
		// when 200 came, 4100 from the west passage, had PostCGMajorClutter applied at 4096 and both ways in shut;
		// he and Freya never got inside.)
		//
		// Only a way another player has gone through: the story shuts what's behind its one player, and the co-op
		// question is whether that's where the party went. A load door is one if another player was last seen in our
		// space by it (a player through a door is no longer sent to us: their last pose is at the door). m6t: every
		// load door within the radius counted, and MQ101 145's AlduinAttackEnableMarker1 (whose opposite children
		// are the inn's front door 00015B6A and the whole unburnt town: FarmInn01 for FarmInnDestroyed02, rubble)
		// was held in both extras' games for the whole run: their inn kept its roof, both jump champions landed on
		// it and fell to the street, and neither ever reached the keep.
		constexpr float kWentThrough = 1000.0f;

		bool ShutsOurWay(const EngineCmd& c)
		{
			const bool enable = EqualsI(c.native, "ObjectReference.Enable") || EqualsI(c.native, "ObjectReference.EnableNoWait");
			const bool disable = EqualsI(c.native, "ObjectReference.Disable") || EqualsI(c.native, "ObjectReference.DisableNoWait");
			auto*      player = RE::PlayerCharacter::GetSingleton();
			auto*      ref = (enable || disable) && c.target ? RE::TESForm::LookupByID<RE::TESObjectREFR>(c.target) : nullptr;
			if (!ref || !player || !net::Enabled()) {
				return false;
			}
			const auto mySpace = replica::SpaceOf(player);
			const auto seen = net::LastSeen();
			const auto wentThrough = [&](RE::TESObjectREFR* a_door) {
				const auto d = a_door->GetPosition();
				return std::any_of(seen.begin(), seen.end(), [&](const net::Seen& s) {
					return s.space == mySpace && std::hypot(s.pos.x - d.x, s.pos.y - d.y, s.pos.z - d.z) < kWentThrough;
				});
			};
			const auto ourWay = [&](RE::TESObjectREFR* a_door) {
				return a_door && !a_door->IsDisabled() && a_door->extraList.HasType<RE::ExtraTeleport>() &&
				       a_door->GetWorldspace() == player->GetWorldspace() && a_door->GetParentCell() && player->GetParentCell() &&
				       a_door->GetParentCell()->IsInteriorCell() == player->GetParentCell()->IsInteriorCell() &&
				       a_door->GetPosition().GetDistance(player->GetPosition()) < 16384.0f && wentThrough(a_door);
			};
			if (disable && ourWay(ref)) {
				return true;
			}
			if (auto* kids = ref->extraList.GetByType<RE::ExtraEnableStateChildren>()) {
				for (auto& h : kids->children) {
					auto kid = h.get();
					auto* link = kid ? kid->extraList.GetByType<RE::ExtraEnableStateParent>() : nullptr;
					const bool opposite = link && (link->flags & 1) != 0;
					if (kid && (enable == opposite) && ourWay(kid.get())) {
						return true;
					}
				}
			}
			return false;
		}

		// Inside, a story change to the world where the party is, while our player is elsewhere in the same cell: it
		// waits until our player gets there. The story changes the world behind its one player, who is always there:
		// MQ101 500 (the player and Hadvar in the box at the bridge's far end) takes the bridge away and puts 20 pieces
		// of rubble on its ends (Fragment_101), cutting off anyone not yet across (docs/coop-hazards/MQ.md class 1).
		// Not actors (the story's people come and go as it says), only things; not outside (the town's burnt swaps
		// span it; m6t's extras missed them for good when they were held). The party: another player in our space
		// within 3000 of a thing changed, we over 1500 from them. Returns where they are (where we must get to).
		std::optional<RE::NiPoint3> Ahead(const EngineCmd& c)
		{
			const bool enable = EqualsI(c.native, "ObjectReference.Enable") || EqualsI(c.native, "ObjectReference.EnableNoWait");
			const bool disable = EqualsI(c.native, "ObjectReference.Disable") || EqualsI(c.native, "ObjectReference.DisableNoWait");
			auto*      player = RE::PlayerCharacter::GetSingleton();
			auto*      ref = (enable || disable) && c.target ? RE::TESForm::LookupByID<RE::TESObjectREFR>(c.target) : nullptr;
			auto*      cell = player ? player->GetParentCell() : nullptr;
			if (!ref || !cell || !cell->IsInteriorCell() || ref->GetParentCell() != cell || !net::Enabled() || ref->As<RE::Actor>()) {
				return std::nullopt;
			}
			std::vector<RE::NiPoint3> things{ ref->GetPosition() };
			if (auto* kids = ref->extraList.GetByType<RE::ExtraEnableStateChildren>()) {
				for (auto& h : kids->children) {
					if (auto kid = h.get(); kid && !kid->As<RE::Actor>() && kid->GetParentCell() == cell) {
						things.push_back(kid->GetPosition());
					}
				}
			}
			const auto mySpace = replica::SpaceOf(player);
			const auto me = player->GetPosition();
			for (const auto& s : net::LastSeen()) {
				const RE::NiPoint3 p{ s.pos.x, s.pos.y, s.pos.z };
				if (s.space != mySpace || me.GetDistance(p) < 1500.0f) {
					continue;
				}
				if (std::any_of(things.begin(), things.end(), [&](const RE::NiPoint3& t) { return t.GetDistance(p) < 3000.0f; })) {
					return p;
				}
			}
			return std::nullopt;
		}

		// The world host's game runs the stage fragments itself, so ShutsOurWay never sees their enables and disables
		// there: the story shuts the way in behind the first player in, and if that's another player the host is shut
		// out (m6w: Freya into Helgen Keep first; DragonAttack 200's PostCGMajorClutter, run in the host's own game,
		// disabled both walk-in passages 00025FAE/00025FB2 while the host was still in the yard; its keep champion,
		// trained on the walk-in passages, circled the double door for the rest of the run). Here, in any game: a load
		// door near our player that the story just shut, which another player went through (last seen by it, gone
		// from our space), is opened again in this game by undoing what shut it (its enable parent, the way a held
		// command is never applied), and shut again once our player is through it (or nobody's been through for a
		// minute: they came back out).
		struct Reopened
		{
			RE::FormID door{ 0 }, what{ 0 }, into{ 0 };
			bool       restoreEnable{ false };
			std::chrono::steady_clock::time_point lastNeeded;
		};
		std::map<RE::FormID, std::chrono::steady_clock::time_point> g_waysSeenOpen;  // load doors near us, last seen enabled
		std::vector<Reopened>                                       g_reopened;
		std::chrono::steady_clock::time_point                       g_waysAt;

		void QueueEnable(RE::FormID a_local, bool a_enable)
		{
			EngineCmd c;
			c.native = a_enable ? "ObjectReference.Enable" : "ObjectReference.Disable";
			c.target = ToServer(a_local);
			OnCommand(std::move(c));
		}

		void KeepOurWayIn()
		{
			const auto now = std::chrono::steady_clock::now();
			if (now - g_waysAt < std::chrono::seconds(1)) {
				return;
			}
			g_waysAt = now;
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player ? player->GetParentCell() : nullptr;
			if (!player || !cell || !net::Enabled() || !ServerRuns()) {
				return;
			}
			const auto mySpace = replica::SpaceOf(player);
			const auto seen = net::LastSeen();
			const auto someoneThrough = [&](RE::TESObjectREFR* a_door) {
				const auto d = a_door->GetPosition();
				return std::any_of(seen.begin(), seen.end(), [&](const net::Seen& s) {
					return s.space == mySpace && s.age > 3.0 && std::hypot(s.pos.x - d.x, s.pos.y - d.y, s.pos.z - d.z) < kWentThrough;
				});
			};
			// The ones opened again: shut once we're through (in the cell it leads to) or no longer needed.
			for (auto it = g_reopened.begin(); it != g_reopened.end();) {
				auto*      door = RE::TESForm::LookupByID<RE::TESObjectREFR>(it->door);
				const bool through = cell->GetFormID() == it->into;
				if (!through && door && someoneThrough(door)) {
					it->lastNeeded = now;
				}
				if (through || now - it->lastNeeded > std::chrono::seconds(60)) {
					logger::info("quests: the way in {:08X} shut again ({})", it->door, through ? "we're through" : "nobody's through it any more");
					QueueEnable(it->what, it->restoreEnable);
					it = g_reopened.erase(it);
					continue;
				}
				++it;
			}
			if (cell->IsInteriorCell()) {
				return;  // (outside: the town's ways into the keep; inside, Ahead holds what changes where the party is)
			}
			RE::TES::GetSingleton()->ForEachReferenceInRange(player, 8192.0f, [&](RE::TESObjectREFR* r) {
				auto* tp = r ? r->extraList.GetByType<RE::ExtraTeleport>() : nullptr;
				if (!tp || !tp->teleportData) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const auto id = r->GetFormID();
				if (!r->IsDisabled()) {
					g_waysSeenOpen[id] = now;
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const auto was = g_waysSeenOpen.find(id);
				if (was == g_waysSeenOpen.end() || now - was->second > std::chrono::seconds(30) ||
				    std::any_of(g_reopened.begin(), g_reopened.end(), [&](const Reopened& o) { return o.door == id; }) || !someoneThrough(r)) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				g_waysSeenOpen.erase(was);
				auto  linked = tp->teleportData->linkedDoor.get();
				auto* into = linked ? linked->GetParentCell() : nullptr;
				Reopened o{ id, id, into ? into->GetFormID() : 0, false, now };
				if (auto* link = r->extraList.GetByType<RE::ExtraEnableStateParent>()) {
					auto parent = link->parent.get();
					if (!parent) {
						return RE::BSContainer::ForEachResult::kContinue;
					}
					o.what = parent->GetFormID();
					o.restoreEnable = !parent->IsDisabled();  // (an opposite child shut by its parent's enable; else by its disable)
				}
				logger::info("quests: the story shut {:08X} (into {:08X}), a way in another player went through, while we're outside: open again here (undoing {:08X})",
					id, o.into, o.what);
				QueueEnable(o.what, !o.restoreEnable);
				g_reopened.push_back(o);
				return RE::BSContainer::ForEachResult::kContinue;
			});
		}

		// ([Experimental] InnWallsServer=0 only; InnWallRules.h says why it is over) The inn's back wall, CollisionInnBackside 000F8213 (an
		// invisible wall at x 15492, y -83861..-83381, z 8728..9306) and 000F8212, held off in this game until our player has landed in the inn, or
		// DragonAttack 200. By default nothing here touches them: the server's enable facts are put on by StatePipe, as every other.
		constexpr RE::FormID                  kInnWalls[] = { 0x000F8213, 0x000F8212 };
		bool                                  g_innLanded = false;
		std::set<RE::FormID>                  g_innWallsHeld;
		std::chrono::steady_clock::time_point g_innAt;

		void HoldInnWalls()
		{
			if (gates::Get().innWallsServer) {
				return;
			}
			const auto now = std::chrono::steady_clock::now();
			if (now - g_innAt < std::chrono::milliseconds(250) || !net::Enabled() || !ServerRuns()) {
				return;
			}
			g_innAt = now;
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* da = RE::TESForm::LookupByID<RE::TESQuest>(0x000D0593);
			if (!player || !da || !player->Is3DLoaded()) {
				return;
			}
			const auto p = player->GetPosition();
			g_innLanded = g_innLanded || innwall::Landed(p.x, p.y, p.z);
			for (auto id : kInnWalls) {
				auto* wall = RE::TESForm::LookupByID<RE::TESObjectREFR>(id);
				if (!wall) {
					continue;
				}
				switch (innwall::Step(false, g_innLanded, da->GetCurrentStageID(), !wall->IsDisabled(), g_innWallsHeld.contains(id))) {
				case innwall::Act::kOff:
					logger::info("quests: inn wall {:08X} on while our player hasn't jumped yet: off here until we land", id);
					wall->Disable();
					g_innWallsHeld.insert(id);
					break;
				case innwall::Act::kOn:
					logger::info("quests: inn wall {:08X} back on ({})", id, g_innLanded ? "we've landed in the inn" : "DragonAttack 200");
					wall->Enable(false);
					g_innWallsHeld.erase(id);
					break;
				default:
					break;
				}
			}
		}

		void OnSyncObjectives(const EngineCmd& c);

		// (r871, [Experimental] AiShows; docs/design/visible-effects.md, server present.rs) A visible effect of the server's own AI on a
		// puppet: `ShieldKin.Show` (args: 0 kind, 1 the server's time it was made, 2 its TTL, then by kind). An event: dropped when it comes
		// past its TTL (the server's clock from the smallest offset seen: made - our receipt) or when the actor is not loaded here, never
		// held. 1 anim: the graph event. (r899) 6 say: the server's bark, Talk.cpp SayLine (args 3 topic, 4 info). 2 attack: the puppet's equipped weapon's draw (bowAttackStart / attackStart / BeginCastRight, as
		// Npcs.cpp's edges) or its loose (attackRelease for a bow). 3 launch: a cosmetic arrow of the puppet's ammo from the server's
		// origin along its direction; its hits are the server's (our player's hurt from a server-driven NPC is undone, Sim.cpp), and the
		// engine's own arrowRelease of a server-driven NPC launches nothing (Attack.cpp ArrowThunk), so there is one arrow on every screen.
		// (r891) A spell's launch (arg 11 the hand, 12 the spell) draws the spell's projectile with no spell on it ([Experimental] AiShowBolts).
		struct AiShows
		{
			double offset = 1e18;  // the smallest (made - receipt) seen: the server's clock minus ours, plus the least latency
			std::uint64_t shown = 0, late = 0, absent = 0;
			// (coordinator, 24 Dec; probe round on 460b: probe-r891-fight-cast, probe-r982-archer-draw) the look words (kind 7) are a state the
			// server sends again while an NPC stands: counted with the events they used up the first 20 `shown` lines within seconds of
			// joining, so no game ever logged the line for a fight's cast or draw and the scenes that ask for it could not pass. Their own count.
			std::uint64_t looks = 0;
			show::ShownLog says;  // (r996) the first shows of each kind on each actor are logged, not the first 20 of the process
		} g_aiShows;

		// (r996, [Experimental] AiShowBow) The bow the server named with a draw into the copy's hand (a puppet's own AI equips nothing). As
		// StatePipe's ledger hand and Loadouts' EquipHand: added to this copy if it carries none, equipped at once, not queued to its AI.
		void HoldNamedBow(RE::Actor* a, std::uint32_t a_subject, RE::FormID a_server)
		{
			auto*      bow = a_server ? RE::TESForm::LookupByID<RE::TESObjectWEAP>(ToLocal(a_server)) : nullptr;
			if (!bow && a_server) {
				unresolved::Record("ShieldKin.Show", a_server);
			}
			auto*      held = a->GetEquippedObject(false);
			const auto heldId = held ? held->GetFormID() : 0;
			if (!show::PutsBow(gates::Get().aiShowBow, bow ? bow->GetFormID() : 0, bow && (bow->IsBow() || bow->IsCrossbow()), heldId)) {
				return;
			}
			if (a->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == bow; }).empty()) {
				a->AddObjectToContainer(bow, nullptr, 1, nullptr);
			}
			RE::ActorEquipManager::GetSingleton()->EquipObject(a, bow, nullptr, 1, nullptr, false, true, false, false);
			auto* now = a->GetEquippedObject(false);
			logger::info("ai-show: {:08X} held {:08X} here: the server's bow {:08X} put in its hand (it holds {:08X})", a_subject, heldId, a_server, now ? now->GetFormID() : 0);
		}

		void ShowAi(const EngineCmd& c)
		{
			const int    kind = c.args.empty() ? 0 : c.args[0].i;
			const double made = Arg(c, 1), ttl = Arg(c, 2), now = Seconds();
			g_aiShows.offset = (std::min)(g_aiShows.offset, made - now);
			if (now + g_aiShows.offset - made > ttl) {
				++g_aiShows.late;
				logger::info("ai-show: kind {} on {:08X} came {:.2f} s late: dropped (an event past its TTL)", kind, c.target, now + g_aiShows.offset - made);
				return;
			}
			if (kind == 7) {
				// (r921; server looks.rs) look: where the server's NPC looks, a state word (args 3 what, 4 why, 5 target, 6..8 point, 9 turn,
				// 10 heading): held per NPC until the next word or its TTL (the server sends it again while it stands), for an NPC that is
				// not loaded here yet too; "nothing" clears ([Experimental] PuppetLookServer; Npcs.cpp)
				const auto iarg = [&c](std::size_t k) { return c.args.size() > k ? c.args[k].i : 0; };
				npcs::SetServerLook(c.target, static_cast<int>(iarg(3)), static_cast<int>(iarg(4)), static_cast<std::uint32_t>(iarg(5)), { Arg(c, 6), Arg(c, 7), Arg(c, 8) }, iarg(9) != 0, Arg(c, 10), ttl);
				++g_aiShows.looks;
				return;
			}
			// (r950, [Experimental] AiShowSpawns; default 1, 0: as before) An actor the server made is known here by its NetId, not by a form of that
			// number: every show of one was dropped as "not loaded", said nowhere (p458 probe-r891-fight-cast: the server told three games 5 casts
			// and bolts of the spawned mage FE00E795, all three had him loaded as FF000D37 and showed none).
			auto* a = !c.target ? nullptr : gates::Get().aiShowSpawns && servermade::Made(c.target) ? spawns::Lookup(c.target) : spawns::Body(ToLocal(c.target));
			if (kind == 6 && a && a->Is3DLoaded()) {
				// (r899) say: the server's bark (server-rs/src/barks.rs), its Death line by a dying actor too
				const bool said = talk::SayLine(a->GetFormID(), ToLocal(FormArg(c, 3)), ToLocal(FormArg(c, 4)));
				logger::info("ai-show: {:08X} says {:08X} (topic {:08X}){}", c.target, FormArg(c, 4), FormArg(c, 3), said ? "" : ": not said here (the topic unknown, or a flat game)");
				++g_aiShows.shown;
				return;
			}
			if (!a || !a->Is3DLoaded() || a->IsDead()) {
				++g_aiShows.absent;  // (not held: an arrow from a second ago means nothing once the archer loads)
				if (!a) {
					unresolved::Ref("ShieldKin.Show", c.target, gates::Get().aiShowSpawns ? unresolved::kAnyActor : unresolved::kPlaced, "over: a moment of a fight", true);
				}
				if (g_aiShows.absent <= 20 || g_aiShows.absent % 100 == 0) {
					logger::info("ai-show: kind {} on {:08X} not shown: {} ({} so far)", kind, c.target, !a ? "no such actor here" : a->IsDead() ? "dead here" : "its 3D is not loaded", g_aiShows.absent);
				}
				return;
			}
			if (kind == 2 && !(c.args.size() > 4 && c.args[4].i != 0)) {
				HoldNamedBow(a, c.target, FormArg(c, 5));  // (r996; an older server names none: nothing)
			}
			const bool say = g_aiShows.says.Says(kind, c.target, now);
			auto*      w = a->GetEquippedObject(false);
			auto*      weap = w ? w->As<RE::TESObjectWEAP>() : nullptr;
			const bool bow = weap && (weap->IsBow() || weap->IsCrossbow());
			const bool spell = w && w->Is(RE::FormType::Spell);
			switch (kind) {
			case 1:
				if (c.args.size() > 3) {
					a->NotifyAnimationGraph(c.args[3].str);
				}
				break;
			case 2: {
				const bool release = c.args.size() > 4 && c.args[4].i != 0;
				if (!release) {
					if (auto* st = a->AsActorState(); st && !st->IsWeaponDrawn()) {
						a->DrawWeaponMagicHands(true);  // (the graph only takes an attack with something drawn)
					}
					a->NotifyAnimationGraph(bow ? "bowAttackStart" : spell ? "BeginCastRight" : "attackStart");
				} else if (bow) {
					a->NotifyAnimationGraph("attackRelease");
				}
				break;
			}
			case 3: {
				if (Arg(c, 11) != 255.0f) {
					// (r891, [Experimental] AiShowBolts) a spell's bolt: the spell's (arg 12) projectile, launched bare (no spell on it: no effect
					// and no damage in any game; the server's Missile decides the hit), from the server's origin along its direction
					const RE::FormID item = FormArg(c, 12);
					auto* sp = item && gates::Get().aiShowBolts ? RE::TESForm::LookupByID<RE::MagicItem>(ToLocal(item)) : nullptr;
					if (!sp && item && gates::Get().aiShowBolts) {
						unresolved::Record("ShieldKin.Show", item);
					}
					auto* eff = sp ? sp->GetCostliestEffectItem() : nullptr;
					auto* proj = eff && eff->baseEffect ? eff->baseEffect->data.projectileBase : nullptr;
					if (!proj) {
						if (item && gates::Get().aiShowBolts) {
							logger::info("ai-show: {:08X} casts {:08X}, which has no projectile here: no bolt drawn", c.target, item);
						}
						break;
					}
					const RE::NiPoint3 from{ Arg(c, 4), Arg(c, 5), Arg(c, 6) };
					const RE::NiPoint3 dir{ Arg(c, 7), Arg(c, 8), Arg(c, 9) };
					RE::Projectile::ProjectileRot rot{ -std::asin(std::clamp(dir.z, -1.0f, 1.0f)), std::atan2(dir.x, dir.y) };
					RE::Projectile::LaunchData d(proj, a, from, rot);
					d.noDamageOutsideCombat = true;
					RE::ProjectileHandle h{};
					RE::Projectile::Launch(&h, d);
					// (r936) which spell's projectile this game drew, and for whom: a dragon's breath is proved by it (fight-flying-dragon)
					logger::info("ai-show: {:08X} casts {:08X}: its projectile {:08X} drawn here", c.target, item, proj->GetFormID());
					break;
				}
				// (r996, [Experimental] AiShowAmmo) the ammo the server named (arg 12: its loadout's), the same arrow on every screen; the copy's
				// own only when none is named (an older server) or this game does not know it. A puppet's AI is off: it has none equipped.
				const RE::FormID named = FormArg(c, 12);
				const auto       draws = [](RE::TESAmmo* x) { return x && x->GetRuntimeData().data.projectile; };
				auto*            theirs = named ? RE::TESForm::LookupByID<RE::TESAmmo>(ToLocal(named)) : nullptr;
				if (!theirs && named) {
					unresolved::Record("ShieldKin.Show", named);
				}
				auto*            own = a->GetCurrentAmmo();
				const auto       which = show::ArrowOf(gates::Get().aiShowAmmo, draws(theirs), draws(own));
				if (which == show::Arrow::kNone) {
					logger::info("ai-show: {:08X} looses with no ammo here: no arrow drawn (the server named {:08X})", c.target, named);
					return;  // (nothing was drawn: not counted or logged as shown)
				}
				auto* ammo = which == show::Arrow::kNamed ? theirs : own;
				const RE::NiPoint3 from{ Arg(c, 4), Arg(c, 5), Arg(c, 6) };
				const RE::NiPoint3 dir{ Arg(c, 7), Arg(c, 8), Arg(c, 9) };
				RE::Projectile::ProjectileRot rot{ -std::asin(std::clamp(dir.z, -1.0f, 1.0f)), std::atan2(dir.x, dir.y) };
				// (no weapon: the engine then stores neither weapon nor ammo on the projectile and its damage stays 0: Projectile's constructor
				// +0x775C20, read r996; the server's Missile decides the hit)
				RE::Projectile::LaunchData d(a, from, rot, ammo, nullptr);
				d.noDamageOutsideCombat = true;
				d.power = 1.0f;
				RE::ProjectileHandle h{};
				RE::Projectile::Launch(&h, d);
				if (say) {
					logger::info("ai-show: {:08X} looses {:08X} ({}): its projectile {:08X} {}", c.target, ToServer(ammo->GetFormID()), which == show::Arrow::kNamed ? "the server's" : "its copy's own",
						ammo->GetRuntimeData().data.projectile->GetFormID(), h.get() ? "drawn here" : "NOT made by the engine");
				}
				break;
			}
			default:
				break;
			}
			++g_aiShows.shown;
			if (say) {  // (r996: with what its right hand holds here)
				logger::info("ai-show: kind {} on {:08X} shown ({} shown, {} late, {} not loaded; holds {:08X})", kind, c.target, g_aiShows.shown, g_aiShows.late, g_aiShows.absent, w ? w->GetFormID() : 0);
			}
		}

		// (r1052, [Experimental] HoldIsOurs, HoldWords.h) a word of the server's on a character it runs: whether the engine call is made. The hold is
		// this client's alone, so a word that writes it is only noted; one that ends it inside the engine runs with the mind guards holding.
		bool WordOnHeld(const EngineCmd& c)
		{
			namespace hw = shieldkin::holdwords;
			auto* a = gates::Get().holdIsOurs && c.target && c.target != 0x14 && c.alias < 0 ? RE::TESForm::LookupByID<RE::Actor>(c.target) : nullptr;
			if (!a) {
				return true;
			}
			hw::Who who{ npcs::InSession(), a->IsPlayerRef(), avatars::IsBody(a), false, npcs::IsServerDriven(a) || npcs::IsReplica(a), gates::Get().noLocalAi };
			const bool servers = hw::Held(who);
			who.dead = a->IsDead();
			const bool on = c.args.empty() || c.args[0].kind != CmdArg::Kind::kBool || c.args[0].i != 0;
			const auto what = hw::Decide(true, hw::Held(who), servers && who.dead, c.native, npcs::AiOffByUs(a), on);
			if (what == hw::Do::kRun) {
				return true;
			}
			if (what == hw::Do::kRunHeld) {
				// (its end is known only for a tracked call, CommandBudget; else the next pass closes the window)
				if (npcs::HoldForWord(a, c.native.c_str(), g_trackId != 0) && g_trackId) {
					g_trackHeld = a->GetFormID();
				}
				return true;
			}
			const auto* st = a->AsActorState();
			const int   life = st ? static_cast<int>(st->GetLifeState()) : -1;
			if (what == hw::Do::kRefuse) {
				logger::warn("quests: {} on {:08X} '{}' ({}) NOT RUN: a word nobody has classified for a character the server runs (HoldWords.h, HoldIsOurs)", c.native, c.target,
					a->GetName(), ArgsText(c));
			} else {
				logger::info("quests: {} on {:08X} '{}' ({}) is the server's fact: noted, no engine call, our hold of it stays (life state {}) (HoldIsOurs)", c.native, c.target,
					a->GetName(), ArgsText(c), life);
			}
			return false;
		}

		void Run(const EngineCmd& c)
		{
			const auto dot = c.native.find('.');
			const std::string cls = dot == std::string::npos ? "" : c.native.substr(0, dot), method = c.native.substr(dot + 1);
			if (gates::Get().openOnAttach && c.target && EqualsI(c.native, "default2StateActivator.SetOpen") && !c.args.empty() && c.args[0].kind == CmdArg::Kind::kBool) {
				// (round 372) a SetOpen queued for an older value is not run after a newer fact (the want for the newer one calls its own)
				if (shieldkin::openattach::Stale(TwoFactOf(ToServer(c.target)), c.args[0].i != 0)) {
					logger::info("quests: {} ({}) on {:08X} is older than the server's latest word ({}): not run", c.native, c.args[0].i != 0 ? "open" : "shut",
						c.target, c.args[0].i != 0 ? "shut" : "open");
					++g_dropped;
					return;
				}
			}
			if (EqualsI(cls, "ShieldKin")) {
				if (EqualsI(method, "SeatOffset")) {
					g_seat = Seat{ FormArg(c, 0), Arg(c, 1), Arg(c, 2), Arg(c, 3), Arg(c, 4) };
					logger::info("quests: seat on {:08X} at {:.0f} {:.0f} {:.0f}, facing {:.0f}", g_seat->vehicle, g_seat->x, g_seat->y, g_seat->z, g_seat->yaw);
				} else if (EqualsI(method, "SyncObjectives")) {
					OnSyncObjectives(c);
				} else if (EqualsI(method, "SetVar")) {
					if (!SetVar(c)) {
						++g_varsSkipped;
					}
				} else if (EqualsI(method, "ServerHolds")) {
					ServerHolds(c);
				} else if (EqualsI(method, "EventQuest")) {
					// (r1024) a quest only a Story Manager starts, started by the server's: noted when it came (OnCommand). Our engine refuses a Start
					// of it ("attempting to start event scoped quest outside of story manager"), and its characters are the server's spawns
				} else if (EqualsI(method, "Nudge") && g_lastMoveMarker) {
					g_nudge = Nudge{ g_lastMoveMarker, { Arg(c, 0), Arg(c, 1), Arg(c, 2) }, std::chrono::steady_clock::now() + std::chrono::seconds(20) };
					logger::info("quests: our spot is by {:08X} ({:.0f} {:.0f} {:.0f}): stepping there once we arrive", g_lastMoveMarker, Arg(c, 0), Arg(c, 1), Arg(c, 2));
				} else if (EqualsI(method, "Show")) {
					if (gates::Get().aiShows) {
						ShowAi(c);  // (r871)
					}
				} else if (EqualsI(method, "Nudge")) {
					logger::warn("quests: a spot ({:.0f} {:.0f} {:.0f}) with no move before it: not held", Arg(c, 0), Arg(c, 1), Arg(c, 2));
				}
				++g_run;
				return;
			}
			const bool move = (EqualsI(c.native, "Game.PlayerDelayedMoveTo") || EqualsI(c.native, "Game.PlayerMoveToFacing")) ||
			                  (c.target == 0x14 && (EqualsI(c.native, "ObjectReference.MoveTo") || EqualsI(c.native, "ObjectReference.MoveToNode")));
			if (move) {
				g_lastMoveMarker = FormArg(c, 0);
				if (g_seat) {
					logger::info("quests: seat on {:08X} released (the player moved to {:08X})", g_seat->vehicle, g_lastMoveMarker);
				}
				g_seat.reset();  // moved off the vehicle
				g_rideVehicle = 0;
			}
			if (EqualsI(c.native, "Game.PlayerQuickExitCart") || (EqualsI(c.native, "Actor.SetVehicle") && c.target == 0x14 && !FormArg(c, 0))) {
				if (g_seat) {
					logger::info("quests: seat on {:08X} released ({})", g_seat->vehicle, c.native);
				}
				g_seat.reset();
				g_rideVehicle = 0;
			} else if (EqualsI(c.native, "Actor.SetVehicle") && c.target == 0x14) {
				g_rideVehicle = FormArg(c, 0);
				g_rideSince = Seconds();
			}
			if (EqualsI(c.native, "Actor.SetRestrained") && c.target && c.target != 0x14) {
				// (StoryRestraint, mq-run round 82) the story's word on this actor's restraint: our replica release never undoes it
				const bool has = !c.args.empty() && c.args[0].kind == CmdArg::Kind::kBool;
				replica::NoteStoryRestraint(ToLocal(c.target), has && c.args[0].i != 0, has);
			}
			if (EqualsI(c.native, "Actor.EnableAI") && c.target && c.target != 0x14) {
				// (r904, AwayNoAi) the story's word on this actor's AI (no argument: Papyrus defaults to true): ours never undoes its off
				const bool has = !c.args.empty() && c.args[0].kind == CmdArg::Kind::kBool;
				replica::NoteStoryAi(ToLocal(c.target), !has || c.args[0].i != 0);
			}
			if (!WordOnHeld(c)) {
				++g_run;
				return;  // (r1052, HoldIsOurs) the server's fact, noted above: no engine call on a character this client holds
			}
			if (AboutControls(c.native)) {
				logger::info("quests: applying {} on {:08X} ({}); before: {}", c.native, c.target, ArgsText(c), ControlsState());
				g_effectOf = c.native;
			}
			if (gates::Get().questStopEndsRetry && EqualsI(c.native, "Quest.Stop")) {  // (r960) nothing starts it again for an older stage
				if (const auto it = g_starting.find(ToLocal(c.target)); it != g_starting.end()) {
					logger::info("quests: {:08X} stopped by the server: stage {} is not set again", c.target, it->second.stage);
					for (auto* a : it->second.madeOptional) {
						a->flags.reset(RE::BGSBaseAlias::FLAGS::kOptional);
					}
					g_starting.erase(it);
				}
			}
			if (EqualsI(c.native, "ObjectReference.SetOpen") && c.target && !c.args.empty() && c.args[0].kind == CmdArg::Kind::kBool) {
				doors::WantOpen(ToServer(c.target), c.args[0].i != 0);  // (kept until the door is so: see Doors.h)
			}
			if (EqualsI(c.native, "ObjectReference.SetLockLevel") && c.target && !c.args.empty() && c.args[0].kind == CmdArg::Kind::kInt) {
				doors::WantLockLevel(ToServer(c.target), c.args[0].i);
			}
			g_running = std::format("{} on {:08X}{} ({}) for quest {:08X}, seq {}", c.native, c.target, c.alias >= 0 ? std::format(" alias {}", c.alias) : "",
				ArgsText(c), c.quest, c.seq);
			watchdog::Story(g_running);
			// The player's equip, not queued. Actor.EquipItem (0x9849C0) calls EquipObject with queueEquip (the process's list at 0x684180), and on the player the list never
			// wears anything: every outfit-wear to batch-1107-0517 ran it with 0 failed and nothing worn, in all three games, where the console's equip wears it.
			if (EqualsI(c.native, "Actor.EquipItem") && c.target == 0x14 && !c.args.empty()) {
				auto* player = RE::PlayerCharacter::GetSingleton();
				auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(FormArg(c, 0));
				if (player && obj) {
					if (player->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == obj; }).empty()) {
						player->AddObjectToContainer(obj, nullptr, 1, nullptr);   // (the native gives one when there is none)
					}
					const auto flag = [&](std::size_t k) { return c.args.size() > k && c.args[k].i != 0; };
					RE::ActorEquipManager::GetSingleton()->EquipObject(player, obj, nullptr, 1, nullptr, false, flag(1), !flag(2), false);
					++g_run;
				} else {
					++g_failed;
					++g_failedBy[c.native];
					logger::warn("quests: {}: no such thing to wear: {:08X}", c.native, FormArg(c, 0));
				}
				return;
			}
			if (gates::Get().playerAddDirect && EqualsI(c.native, "ObjectReference.AddItem") && c.target == 0x14 && !c.args.empty()) {
				auto* player = RE::PlayerCharacter::GetSingleton();
				auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(FormArg(c, 0));
				if (player && obj && !obj->Is(RE::FormType::LeveledItem)) {
					const int  n = c.args.size() > 1 && c.args[1].kind == CmdArg::Kind::kInt ? (std::max)(1, c.args[1].i) : 1;
					const auto held = [&] {
						int k = 0;
						for (const auto& [o, cnt] : player->GetInventoryCounts([&](RE::TESBoundObject& a_o) { return &a_o == obj; })) {
							k += cnt;
						}
						return k;
					};
					const int before = held();
					player->AddObjectToContainer(obj, nullptr, n, nullptr);
					logger::info("quests: AddItem {:08X} x{} on our player for quest {:08X} (the native's add, PlayerAddDirect): held {} -> {}", ToServer(obj->GetFormID()), n,
						c.quest, before, held());
					++g_run;
					return;
				}
			}
			// (r1069, SafeActorMove) a story move of a reference the engine has not initialised yet ends in the same engine call as our own moves:
			// held with the words whose target is not here yet, run once its cell is attached
			if (c.target && c.target != 0x14 && c.alias < 0 && moverules::MoveWord(c.native)) {
				if (auto* ref = Ref(c.target); ref && !safemove::Ready(ref, true, "a story word")) {
					++g_absentHeld;
					logger::info("quests: {} on {:08X}: held until the engine has initialised it (SafeActorMove)", c.native, c.target);
					g_absent.Put(AbsentKey(c), 0, {}, 0.0, Seconds() + 600.0, c);
					return;
				}
			}
			if (Flat(c.native, c) || Dispatch(cls, method, c.target, c.args, c.alias) || Direct(c)) {
				++g_run;
			} else if ((gates::Get().holdOrders || show::HoldsAbsent(false, gates::Get().holdEnables, Family(c.native))) && c.target && c.target != 0x14 &&
			           c.alias < 0 && !HereToRun(c.target) && (c.native.starts_with("ObjectReference.") || c.native.starts_with("Actor."))) {
				// (HoldOrders; or HoldEnables, mq-run round 87: an Enable/Disable alone, ShowRules.h, so leg 4's skeever loads enabled here)
				// not in this game's memory yet: held until it is (its cell loads), not failed for good
				g_busy = false;
				++g_absentHeld;
				logger::info("quests: {} on {:08X}: not in this game yet: held until it is", c.native, c.target);
				g_absent.Put(AbsentKey(c), 0, {}, 0.0, Seconds() + 600.0, c);
			} else {
				++g_failed;
				++g_failedBy[c.native];
				logger::warn("quests: couldn't run {} on {:08X}", c.native, c.target);
			}
		}

		// Our player's seat on a story vehicle, every frame. (mq-run round 392, RideSeatRules.h) On MQ101's ride the seat's origin is the
		// SERVER's cart (its horse's pose + the hitch) with [Experimental] RideSeatFromServer, whether or not the cart reference is loaded
		// or where it reads back; else the cart reference's read-back, as before. Either way one `ride-seat:` line a second while the
		// ride lasts tells the server's pose, where the cart was placed, where it reads back, the 3D of cart and horse, our root and what
		// held it (the probe's evidence: a cart written back while loaded, or one that unloaded). No handle is kept: looked up each frame.
		// (round 392, the seats as server facts) With the switch the seat's spot is the server's `ride` fact's row of `shieldkin.ride
		// seats` for EVERY slot, the host's included: the host (no SeatOffset; seated by its engine's SetVehicle) is held at the same
		// server pose + its row as a joiner. Its engine's vehicle link and sitting idle are left as they are (the least invasive: nothing
		// is unseated or re-seated, only the position is written each frame, after the engine's own update); its facing stays the
		// engine's (RideSeatRules.h FaceHeld). The story's own seat order is still what holds this game's player: the fact alone holds
		// nobody (it lasts to MQ101 50, the story may unseat the player before). The line's `eng` is where the engine had our root in
		// the server cart's frame BEFORE this frame's write: with `src engine` the vanilla seat's own offset (what slot 1's row should be).
		void HoldSeat()
		{
			namespace rs = shieldkin::rideseat;
			auto* player = RE::PlayerCharacter::GetSingleton();
			if ((!g_seat && !g_rideVehicle) || !player) {
				g_seatWrote.reset();
				return;
			}
			const bool         gate = gates::Get().rideSeatFromServer;
			npcs::RideSeatView own;
			const bool         fact = gate && npcs::RideSeatOf(net::MyId(), own);
			const RE::FormID   vehicle = fact ? own.row.cart : g_seat ? g_seat->vehicle : g_rideVehicle;
			if (!vehicle) {
				return;
			}
			auto*          cart = Ref(vehicle);
			const bool     cartLoaded = cart && cart->Is3DLoaded();
			npcs::RideView ride;
			const bool     onRide = fact ? (ride = own.ride, true) : npcs::RideOf(vehicle, ride);
			const bool     serverPose = onRide && ride.server;
			const rs::Pose placed = serverPose ? rs::Cart(ride.horsePose, ride.hitch, ride.dyaw) : rs::Pose{};
			const auto     src = rs::Pick(gate, true, g_seat.has_value(), fact, serverPose, cartLoaded);
			// (the seat's spot: the fact's row, else the story's offset; neither: the engine's seat, nothing written)
			const rs::V3       spot = fact ? own.row.at : g_seat ? rs::V3{ g_seat->x, g_seat->y, g_seat->z } : rs::V3{};
			const float        face = fact ? own.row.faceDeg : g_seat ? g_seat->yaw : 0.0f;
			const RE::NiPoint3 before = player->GetPosition();
			const float        beforeYaw = player->GetAngleZ();
			if (src == rs::Source::kServer) {
				const auto seat = rs::Seat(placed, spot, face);
				// (r860, [Experimental] RideOwnFirstSeat; RideSeatRules.h FirstSeat) one's own road's first seat can be thousands of
				// units from the new game's spawn: reached under a fade to black (the engine's: FadeOutGame, VR holds it with
				// FadeOutGameRemain), back from black once the cart is drawn at the seat. Not moved while the screen goes black.
				{
					const double nowJ = Seconds();
					const rs::V3 fromJ = rs::JumpFrom(gates::Get().rideSeatJumpOnce, g_seatWrote.has_value(), g_seatWrote.value_or(rs::V3{}), { before.x, before.y, before.z });  // (r1121)
					const float  offJ = rs::Flat(fromJ, seat.at);
					const bool   cartHere = cartLoaded && cart && rs::Flat({ cart->GetPositionX(), cart->GetPositionY(), cart->GetPositionZ() }, placed.at) < rs::kStray;
					const auto   j = rs::FirstSeat(gates::Get().rideOwnFirstSeat, g_seatJump, nowJ - g_seatJumpAt, nowJ - g_seatJumpDone, offJ, cartHere);
					const auto   fade = [](bool a_out) {  // (Travel.cpp's Fade: to black in 0.5 s and held, or back from it)
						EngineCmd c;
						c.native = a_out && REL::Module::IsVR() ? "Game.FadeOutGameRemain" : "Game.FadeOutGame";
						CmdArg b, f;
						b.kind = CmdArg::Kind::kBool, f.kind = CmdArg::Kind::kFloat;
						b.i = a_out, c.args.push_back(b);
						b.i = 1, c.args.push_back(b);
						f.f = 0.0f, c.args.push_back(f);
						f.f = 0.5f, c.args.push_back(f);
						OnCommand(std::move(c));
					};
					if (j == rs::Jump::kFadeOut) {
						g_seatJump = true, g_seatJumpAt = nowJ;
						fade(true);
						logger::info("ride-seat: our seat is {:.0f} units off ({:.0f},{:.0f},{:.0f}): to black, then there", offJ, seat.at.x, seat.at.y, seat.at.z);
						return;
					}
					if (j == rs::Jump::kWait) {
						return;
					}
					if (j == rs::Jump::kFadeIn) {
						g_seatJump = false, g_seatJumpDone = nowJ;
						fade(false);
						logger::info("ride-seat: at our seat after {:.1f} s black (the cart {}): back from black", nowJ - g_seatJumpAt, cartHere ? "drawn there" : "not drawn yet");
					}
				}
				player->SetPosition(RE::NiPoint3{ seat.at.x, seat.at.y, seat.at.z }, true);
				g_seatWrote = seat.at;  // (r1121)
				if (rs::FaceHeld(g_seat.has_value())) {
					player->SetAngle({ player->GetAngleX(), player->GetAngleY(), seat.yaw });
				}
			} else if (src == rs::Source::kCart) {
				const float a = cart->GetAngleZ();
				const RE::NiPoint3 at{ cart->GetPositionX() + g_seat->x * std::cos(a) + g_seat->y * std::sin(a),
					cart->GetPositionY() - g_seat->x * std::sin(a) + g_seat->y * std::cos(a), cart->GetPositionZ() + g_seat->z };
				player->SetPosition(at, true);
				player->SetAngle({ player->GetAngleX(), player->GetAngleY(), a + g_seat->yaw * 3.14159265f / 180.0f });
			}
			const double now = Seconds();
			if (!onRide || now - g_rideLogAt < 1.0) {
				return;
			}
			g_rideLogAt = now;
			auto*              horse = Ref(ride.horse);
			const RE::NiPoint3 read = cart ? cart->GetPosition() : RE::NiPoint3{};
			const RE::NiPoint3 root = player->GetPosition();
			const float        stray = serverPose && cart ? rs::Flat({ read.x, read.y, read.z }, placed.at) : -1.0f;
			const float        off = serverPose ? rs::Flat({ root.x, root.y, root.z }, placed.at) : -1.0f;
			const std::string  seat = fact || g_seat ? std::format("slot({:.0f},{:.0f},{:.0f})", spot.x, spot.y, spot.z) : std::string("engine");
			const rs::Pose     eng = serverPose ? rs::EngineSeat(placed, { before.x, before.y, before.z }, beforeYaw) : rs::Pose{};
			const std::string  engText = serverPose ? std::format("({:.1f},{:.1f},{:.1f}) face {:.0f}", eng.at.x, eng.at.y, eng.at.z, eng.yaw) : std::string("(-) face -");
			logger::info("ride-seat: cart {:08X} horse {:08X} server {} ({:.0f},{:.0f},{:.0f}) yaw {:.2f} age {:.1f} placed ({:.0f},{:.0f},{:.0f}) read ({:.0f},{:.0f},{:.0f}) stray {:.0f} 3d cart={} horse={} player ({:.0f},{:.0f},{:.0f}) off {:.0f} seat {} src {} slot {} by {} me #{} eng {}{}{}",
				vehicle, ride.horse, serverPose ? 1 : 0, ride.horsePose.at.x, ride.horsePose.at.y, ride.horsePose.at.z, ride.horsePose.yaw, ride.age, placed.at.x, placed.at.y,
				placed.at.z, read.x, read.y, read.z, stray, cartLoaded ? 1 : 0, horse && horse->Is3DLoaded() ? 1 : 0, root.x, root.y, root.z, off, seat, rs::Name(src),
				fact ? own.slot : 0, rs::By(gate, g_seat.has_value(), fact), net::MyId(), engText, serverPose && rs::Strayed(cartLoaded, stray) ? " STRAY" : "",
				rs::Far(serverPose, now - g_rideSince, off) ? " FAR" : "");
		}

		// The aliases a quest needs filled that can't be here, as "name(id): why" (and, with a_out, the aliases themselves).
		std::string Blockers(RE::TESQuest* a_quest, std::vector<RE::BGSBaseAlias*>* a_out = nullptr)
		{
			using F = RE::BGSBaseAlias::FLAGS;
			using T = RE::BGSBaseAlias::FILL_TYPE;
			std::string out;
			for (auto* base : a_quest->aliases) {
				if (!base || base->GetTypeString() != "Ref" || base->flags.any(F::kOptional)) {
					continue;
				}
				auto*              alias = static_cast<RE::BGSRefAlias*>(base);
				RE::TESObjectREFR* ref = nullptr;
				std::string        why;
				if (alias->fillType == T::kForced) {
					ref = alias->fillData.forced.forcedRef.get().get();
					why = ref ? "" : "its reference isn't here";
				} else if (alias->fillType == T::kFromExternal) {
					auto* ext = alias->fillData.fromExternal.externalQuest;
					for (std::uint32_t k = 0; ext && k < ext->aliases.size(); ++k) {
						if (auto* a = ext->aliases[k]; a && a->aliasID == alias->fillData.fromExternal.externalAlias && a->GetTypeString() == "Ref") {
							ref = static_cast<RE::BGSRefAlias*>(a)->GetReference();
						}
					}
					why = ref ? "" : std::format("{:08X}'s alias {} is empty", ext ? ext->GetFormID() : 0, alias->fillData.fromExternal.externalAlias);
				} else if (alias->fillType == T::kUniqueActor) {
					// (mq-run round 41: round 40's tower stall blamed TowerCollision(159); a unique actor's alias, e.g.
					// ImperialSoldierFodderC01 0x80, dead, disabled or reserved, blocks the start the same way and was never named)
					auto* npc = alias->fillData.uniqueActor.uniqueActor;
					ref = npc ? npc->GetUniqueActor() : nullptr;
					why = ref ? "" : std::format("its unique actor {:08X} has no reference here", npc ? npc->GetFormID() : 0);
				} else {
					continue;  // (conditions, events, near-alias fills: not checked)
				}
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				if (ref && ref->IsDisabled() && !alias->flags.any(F::kAllowDisabled)) {
					why = std::format("{:08X} disabled", ref->GetFormID());
				} else if (actor && actor->IsDead() && !alias->flags.any(F::kAllowDead)) {
					why = std::format("{:08X} dead", ref->GetFormID());
				} else if (ref && !alias->flags.any(F::kAllowReserved)) {
					// reserved: another quest's alias that holds it with Reserves (its ExtraAliasInstanceArray)
					if (auto* xa = ref->extraList.GetByType<RE::ExtraAliasInstanceArray>()) {
						for (auto* d : xa->aliases) {
							if (d && d->quest && d->quest != a_quest && d->alias && d->alias->flags.any(F::kReserves)) {
								why = std::format("{:08X} reserved by {:08X} alias {}", ref->GetFormID(), d->quest->GetFormID(), d->alias->aliasID);
								break;
							}
						}
					}
				}
				if (!why.empty()) {
					out += std::format("{}{}({}): {}", out.empty() ? "" : ", ", base->aliasName.c_str(), base->aliasID, why);
					if (a_out) {
						a_out->push_back(base);
					}
				}
			}
			return out.empty() ? "no forced, external or unique-actor alias to blame" : out;
		}

		void SetStage(RE::FormID a_quest, std::uint16_t a_stage)
		{
			std::vector<CmdArg> arg(1);
			arg[0].kind = CmdArg::Kind::kInt, arg[0].i = a_stage;
			if (Dispatch("Quest", "SetCurrentStageID", a_quest, arg)) {
				++g_applied;
			}
		}

		// The objectives and quest markers each quest shows, as the server's record has them (ShieldKin.SyncObjectives): a quest
		// the server started or a stage it set may not have shown them here (the fragment that does ran on the server, or
		// not at all in a console-set stage). Applied until this game's journal has them, never taken back: idempotent.
		struct WantObjectives
		{
			std::set<int>                         displayed, completed, failed;
			std::chrono::steady_clock::time_point next{}, until{};
		};
		std::map<RE::FormID, WantObjectives> g_wantObjectives;  // local quest -> what the server shows
		std::uint64_t                        g_objectivesShown = 0;

		std::set<int> IndexList(const EngineCmd& c, std::size_t a_at)
		{
			std::set<int> out;
			if (a_at < c.args.size()) {
				std::string_view text = c.args[a_at].str;
				while (!text.empty()) {
					const auto comma = text.find(',');
					const auto part = text.substr(0, comma);
					if (!part.empty()) {
						out.insert(std::atoi(std::string(part).c_str()));
					}
					text = comma == std::string_view::npos ? std::string_view{} : text.substr(comma + 1);
				}
			}
			return out;
		}

		void OnSyncObjectives(const EngineCmd& c)
		{
			const auto local = ToLocal(c.target);
			if (!local || !RE::TESForm::LookupByID<RE::TESQuest>(local)) {
				return;  // not in this game
			}
			auto& w = g_wantObjectives[local];
			w.displayed = IndexList(c, 0), w.completed = IndexList(c, 1), w.failed = IndexList(c, 2);
			w.next = {};
			w.until = std::chrono::steady_clock::now() + std::chrono::seconds(120);
		}

		// Makes the journal show what the server records. Returns true when it does (or the quest can't).
		bool ApplyObjectives(RE::FormID a_id, const WantObjectives& w)
		{
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(a_id);
			if (!quest) {
				return true;
			}
			if (!Runs(quest) || !quest->IsRunning()) {
				return false;  // (setting objectives on a quest that isn't running does nothing; try again once it is)
			}
			const auto stateOf = [&](int a_index) -> int {
				for (auto* o : quest->objectives) {
					if (o && o->index == a_index) {
						return o->state.underlying();
					}
				}
				return -1;  // not an objective of this quest here
			};
			using S = RE::QUEST_OBJECTIVE_STATE;
			// SetObjectiveDisplayed(int, bool = true, bool force = false); SetObjectiveCompleted / Failed(int, bool = true):
			// the VM wants every parameter.
			const auto dispatch = [&](const char* a_method, int a_index) {
				const bool          display = EqualsI(a_method, "SetObjectiveDisplayed");
				std::vector<CmdArg> arg(display ? 3 : 2);
				arg[0].kind = CmdArg::Kind::kInt, arg[0].i = a_index;
				arg[1].kind = CmdArg::Kind::kBool, arg[1].i = 1;
				if (display) {
					arg[2].kind = CmdArg::Kind::kBool, arg[2].i = 0;
				}
				Dispatch("Quest", a_method, a_id, arg);
			};
			bool        done = true;
			std::string did;
			const auto  apply = [&](const std::set<int>& a_set, auto&& a_has, const char* a_method, const char* a_what) {
				for (int i : a_set) {
					const int st = stateOf(i);
					if (st < 0) {
						continue;
					}
					if (!a_has(st)) {
						dispatch(a_method, i);
						did += std::format(" {}{}", a_what, i);
						done = false;  // (checked again next time: the call lands on the VM's thread)
					}
				}
			};
			const auto shown = [](int s) { return s != static_cast<int>(S::kDormant); };
			const auto completed = [](int s) { return s == static_cast<int>(S::kCompleted) || s == static_cast<int>(S::kCompletedDisplayed); };
			const auto failed = [](int s) { return s == static_cast<int>(S::kFailed) || s == static_cast<int>(S::kFailedDisplayed); };
			// (a completed or failed objective was displayed: only dormant ones need displaying first)
			std::set<int> display = w.displayed;
			display.insert(w.completed.begin(), w.completed.end());
			display.insert(w.failed.begin(), w.failed.end());
			apply(display, shown, "SetObjectiveDisplayed", "+");
			if (!did.empty()) {
				// (their completions on a later pass: the display has to land first)
				++g_objectivesShown;
				logger::info("quests: {:08X} '{}' shows the server's objectives:{}", a_id, quest->GetName(), did);
				return false;
			}
			apply(w.completed, completed, "SetObjectiveCompleted", "done ");
			apply(w.failed, failed, "SetObjectiveFailed", "failed ");
			if (!did.empty()) {
				++g_objectivesShown;
				logger::info("quests: {:08X} '{}' shows the server's objectives:{}", a_id, quest->GetName(), did);
			}
			return done;
		}

		void SyncObjectives()
		{
			const auto now = std::chrono::steady_clock::now();
			for (auto it = g_wantObjectives.begin(); it != g_wantObjectives.end();) {
				auto& [id, w] = *it;
				if (now >= w.next) {
					w.next = now + std::chrono::seconds(1);
					if (ApplyObjectives(id, w) || now > w.until) {
						it = g_wantObjectives.erase(it);
						continue;
					}
				}
				++it;
			}
		}

		// (r874, 12-20) ReportObjectives (the world host's game telling the server the objectives its journal showed, [Experimental]
		// ObjectiveReport) is retired: a game doing the server's work; the server's own scripts set every objective (SyncObjectives shows them).

		void RetryStarts()
		{
			const auto now = std::chrono::steady_clock::now();
			for (auto it = g_starting.begin(); it != g_starting.end();) {
				auto& [id, st] = *it;
				auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(id);
				if (!quest || Runs(quest)) {
					if (quest && st.tries > 0) {
						logger::info("quests: {:08X} '{}' runs here now (stage {} set {} times{})", id, quest->GetName(), st.stage, st.tries + 1,
							st.relaxed ? std::format("; started with {} alias(es) made optional here, their flags put back", st.madeOptional.size()) : "");
					}
					for (auto* a : st.madeOptional) {  // (QuestStartRules.h Restored: only the bit we set)
						a->flags.reset(RE::BGSBaseAlias::FLAGS::kOptional);
					}
					it = g_starting.erase(it);
					continue;
				}
				if (now >= st.next) {
					if (st.tries++ == 0) {
						logger::warn("quests: {:08X} '{}' didn't start for the server's stage {}{}; setting it again until it does. Blocking: {}", id,
							quest->GetName(), st.stage, quest->IsStarting() ? " (still starting)" : "", Blockers(quest));
					}
					// ([Experimental] QuestStartRelax, QuestStartRules.h; round 81) the server runs this quest: after the engine's refusals,
					// the aliases that can't fill here are made optional (this game only) so the start follows the server's
					std::vector<RE::BGSBaseAlias*> blocking;
					if (!st.relaxed && st.tries >= queststart::kRelaxAfterTries) {
						const auto why = Blockers(quest, &blocking);
						if (queststart::RelaxNow(gates::Get().questStartRelax, ServerRuns(), st.tries, static_cast<int>(blocking.size()), st.relaxed)) {
							st.relaxed = true;
							for (auto* a : blocking) {
								a->flags.set(RE::BGSBaseAlias::FLAGS::kOptional);
								st.madeOptional.push_back(a);
							}
							logger::warn("quests: {:08X} '{}' still refused for the server's stage {} after {} sets: its aliases {} made optional here, "
							             "so it starts as the server's runs (QuestStartRelax)",
								id, quest->GetName(), st.stage, st.tries, why);
						}
					}
					st.next = now + std::chrono::seconds(st.tries < 10 ? 3 : 30);  // (a radiant quest never will)
					{
						std::scoped_lock l(g_lock);
						g_applying[{ st.quest, st.stage }] = now;
					}
					SetStage(id, st.stage);
				}
				++it;
			}
		}

		// (StageConform, sk/net/StageRule.h, docs/design/shared-story.md "Every game follows the ledger") Each quest the server
		// has told us a stage of ends at the ledger's latest stage, whatever this save had done: once that stage has held
		// 1.5 s in the world with none of the quest's stages waiting here, a quest still elsewhere either has the stage set (it hasn't run
		// here; if the quest hasn't moved 2 s later, the engine refused it as run) or, when this save has run it already (SetStage would be skipped for good:
		// MQ102A's 10 on m8ck-cave, MQ202's 130 after 130's own fragment had set 50), its current-stage marker is moved to
		// it: no fragment, no journal entry, nothing undone (Skyrim can't un-run a stage; its done flags stay).
		struct Conform
		{
			std::uint16_t                         want = 0;
			std::chrono::steady_clock::time_point since{}, next{};
			int                                   tries = 0;
		};
		std::map<std::uint32_t, Conform>      g_conform;  // server quest -> the ledger stage being followed
		// (mq-run round 301, TalkStageFirst) server quests a held conversation waits on: their ledger stage is set at once (no 1.5 s
		// settle; a refused SetStage is taken as "ran here" after 0.3 s, not 2 s). Expires 10 s after the last ask.
		std::map<std::uint32_t, std::chrono::steady_clock::time_point> g_hurry;
		// (mq-run round 139, sk/net/StageRule.h KeepFollowing) how often each quest fell back from its ledger stage after reaching it here:
		// one that keeps falling back (its own engine restarts it) is left after kFollowEpisodes
		struct Followed
		{
			std::uint16_t want = 0;
			int           fallbacks = 0;
			bool          reached = false;  // at `want` here since its last fall back
			bool          logged = false;
		};
		std::map<std::uint32_t, Followed> g_followed;  // server quest -> its fall-backs from the ledger stage `want`
		std::chrono::steady_clock::time_point g_conformAt{};
		std::uint64_t                         g_marked = 0, g_conformSet = 0;
		// (r1085, 12-27, [Experimental] StagePutBackNow; StageRule.h PutBackNow) the server quests it said a stage of since the last look
		std::mutex              g_toldLock;
		std::set<std::uint32_t> g_told;

		// (r1063, 12-26, [Experimental] StageShown; sk/net/StageRule.h SaysShown, server stageshown.rs) the stage each quest was last said to stand
		// at here (server quest -> stage): our engine's own report of one, or a `shieldkin.stage shows`. Guarded: a report comes on the event's thread.
		std::mutex                             g_shownLock;
		std::map<std::uint32_t, std::uint16_t> g_shownSaid;

		void SayStageShown(std::uint32_t a_quest, std::uint16_t a_cur, std::uint16_t a_ledger)
		{
			if (!gates::Get().stageShown) {
				return;
			}
			{
				std::scoped_lock l(g_shownLock);
				const auto       it = g_shownSaid.find(a_quest);
				const auto       last = it == g_shownSaid.end() ? std::nullopt : std::optional<std::uint16_t>(it->second);
				if (!sk::net::stage::SaysShown(last, a_cur, a_ledger)) {
					return;
				}
				if (a_cur == a_ledger) {
					g_shownSaid.erase(it);
				} else {
					g_shownSaid[a_quest] = a_cur;
				}
			}
			net::SendReliable(sk::net::Encode(sk::net::ModEvent{ net::MyId(), sk::net::kBroadcast, std::string("shieldkin.stage"), std::string("shows"),
				std::format("{:08X} {}", a_quest, a_cur) }));
		}

		void ConformToLedger()
		{
			const auto now = std::chrono::steady_clock::now();
			std::erase_if(g_hurry, [&](const auto& h) { return now - h.second > std::chrono::seconds(10); });
			if (!gates::Get().stageConform || !g_mapped || !ServerRuns() || now - g_conformAt < std::chrono::milliseconds(g_hurry.empty() ? 500 : 100)) {
				return;
			}
			g_conformAt = now;
			// (in the world, not loading: within the divergence check's 5 s grace of a fresh load, so no divergence is logged)
			auto*      player = RE::PlayerCharacter::GetSingleton();
			auto*      ui = RE::UI::GetSingleton();
			const bool inWorld = player && player->Is3DLoaded() && ui && !ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) && !ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
			if (!inWorld) {
				g_conform.clear();
				g_hurry.clear();
				return;
			}
			std::set<std::uint32_t> waiting;  // quests with a server stage still to set here
			for (const auto& [q, s] : g_stageQueue) {
				waiting.insert(q);
			}
			{
				std::scoped_lock l(g_lock);
				for (const auto& [q, s] : g_stages) {
					waiting.insert(q);
				}
			}
			for (const auto& [q, st] : story::AuthorityStages()) {
				auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(ToLocal(q));
				if (!quest || !Runs(quest) || waiting.contains(q) || g_starting.contains(quest->GetFormID())) {
					g_conform.erase(q);
					continue;
				}
				const auto cur = quest->GetCurrentStageID();
				SayStageShown(q, cur, st);
				{
					std::scoped_lock l(g_toldLock);
					if (g_told.erase(q) && sk::net::stage::PutBackNow(gates::Get().stagePutBackNow, cur, st)) {
						g_hurry[q] = now;  // (r1085)
					}
				}
				auto&      f = g_followed[q];
				if (f.want != st) {
					f = Followed{ st };
				}
				if (cur == st) {
					f.reached = true;
					g_conform.erase(q);
					g_hurry.erase(q);
					continue;
				}
				if (f.reached) {  // (it was at the ledger's stage here and is not now)
					f.reached = false;
					++f.fallbacks;
				}
				if (!sk::net::stage::KeepFollowing(f.fallbacks)) {
					if (!f.logged) {
						f.logged = true;
						logger::warn("quests: {:08X} '{}' fell back to {} here {} times after reaching the ledger's {} (its own engine resets it): left where it is",
							q, quest->GetName(), cur, f.fallbacks, st);
					}
					g_conform.erase(q);
					continue;
				}
				auto& c = g_conform[q];
				if (c.want != st || c.since == std::chrono::steady_clock::time_point{}) {
					c = Conform{ st, now, now, 0 };  // (a new ledger stage: let it settle)
				}
				// Done here: in the executed list, or a SetStage of it already tried and the quest didn't move (the engine
				// refused it as run: the executed list doesn't hold every stage that ran; gym batch-1107-2049, MQ102A 10 on
				// m8ck-cave: not listed, SetStage(10) three times, no stage event, still at 30).
				const auto act = sk::net::stage::Decide(cur, StageDone(quest, st) || c.tries > 0, st);
				const bool hurry = g_hurry.contains(q);  // (a conversation waits on it: no settle)
				if ((!hurry && now - c.since < std::chrono::milliseconds(1500)) || now < c.next) {
					continue;
				}
				if (act == sk::net::stage::Act::kMark) {
					logger::info("quests: {:08X} '{}' is at {} here; the ledger's stage {} ran here already ({}): current stage set to {}, nothing re-run",
						q, quest->GetName(), cur, st, c.tries > 0 ? "SetStage was refused" : "SetStage would be skipped", st);
					watchdog::Story(std::format("ledger stage {:08X} {} marked here (was {})", quest->GetFormID(), st, cur));
					quest->currentStage = st;
					f.reached = true;
					++g_marked;
					g_conform.erase(q);
				} else {
					logger::info("quests: {:08X} '{}' is at {} here, the ledger at {} (not run here): setting it (try {})", q, quest->GetName(), cur, st, c.tries + 1);
					{
						std::scoped_lock l(g_lock);
						g_applying[{ q, st }] = now;  // (its stage event is the server's, not ours to report)
					}
					SetStage(quest->GetFormID(), st);
					++g_conformSet;
					++c.tries;
					c.next = now + (hurry ? std::chrono::milliseconds(300) : std::chrono::milliseconds(2000));  // (a stage that runs moves the quest within frames)
				}
			}
		}

		// (mq-run round 229, KnockHoldRules.h PlayerStep; [Experimental] PlayerGetUp) our player left in a knock state: Freya's game,
		// batch-1202-1135, sat in knock state 5 for 42 minutes from the leg's seed placement and never moved under stick input. Said every
		// 10 s with what holds the body (the ragdoll, its 3D root against the reference's place), and the engine's knock cycle asked again.
		void WatchPlayerKnock()
		{
			static brawl::knock::PlayerWatch w;
			auto*                            player = RE::PlayerCharacter::GetSingleton();
			const auto*                      st = player ? player->AsActorState() : nullptr;
			if (!st) {
				return;
			}
			// (mq-run round 301) once per load: a load resets the stand-up
			static bool s_stoodThisLoad = false;
			if (auto* ui = RE::UI::GetSingleton(); ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME)) {
				s_stoodThisLoad = false;
				w = brawl::knock::PlayerWatch{};
				return;
			}
			const double now = std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
			const int    ks = static_cast<int>(st->GetKnockState());
			const bool   dead = player->IsDead() || st->IsBleedingOut() || coop::Downed();  // (downed by the server's rule: its get-up is the respawn's)
			const bool   held = brawl::bodies::Owns(player->GetFormID());
			const auto   act = brawl::knock::PlayerStep(w, ks, dead, held, now);
			if (act == brawl::knock::PlayerAct::kNone) {
				return;
			}
			auto*       root = player->Get3D();
			const float rootZ = root ? root->world.translate.z : 0.0f;
			// (mq-run round 301: corrects round 229's ask, a PushActorAway that put the ragdoll back in the world and threw her to z 16998)
			// stood up ONCE per load, never thrown: state 5 is kQueued (the get-up's start, waiting for the behaviour graph to begin the clip,
			// RAGDOLL.md 3); a save taken in it loads with a first-person graph that never starts the clip. The ragdoll out of the world by
			// the engine's own remove (Papyrus ObjectReference.ForceRemoveRagdollFromWorld), the knock bits (+0xC0 bits 25-27) to normal as
			// the process update leaves them when a get-up ends, then the server's validated spot beside a standing mate (coop `upspot`,
			// respawnspot.rs).
			const bool ask = act == brawl::knock::PlayerAct::kGetUp && gates::Get().playerGetUp && !s_stoodThisLoad;
			logger::info("quests: our player is in knock state {} for {:.0f} s (ragdoll {}, 3D root z {:.0f} against the place's {:.0f}, mount {}){}; {}", ks,
				now - w.since, player->IsInRagdollState(), rootZ, player->GetPositionZ(), player->IsOnMount(),
				ask ? ": stood up once (ragdoll out of the world, knock state normal, the server's spot beside a mate asked)" : "", ControlsState());
			if (ask) {
				s_stoodThisLoad = true;
				EngineCmd c;
				c.native = "ObjectReference.ForceRemoveRagdollFromWorld", c.target = 0x14;
				OnCommand(std::move(c));
				if (auto* as = player->AsActorState()) {
					as->actorState1.knockState = RE::KNOCK_STATE_ENUM::kNormal;
				}
				coop::AskUpSpot();
			}
		}

		void ApplyNudge()
		{
			if (!g_nudge) {
				return;
			}
			auto* marker = Ref(g_nudge->marker);
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!marker || !player || std::chrono::steady_clock::now() > g_nudge->until) {
				logger::info("quests: never arrived by {:08X} ({}): our spot there not taken", g_nudge->marker, marker ? "20 s passed" : "no such marker here");
				g_nudge.reset();
				return;
			}
			if (player->GetPosition().GetDistance(marker->GetPosition()) > 96.0f) {
				return;  // not there yet (the move may be delayed)
			}
			const RE::NiPoint3 to = marker->GetPosition() + g_nudge->delta;
			const auto from = player->GetPosition();
			player->SetPosition(to, true);
			logger::info("quests: stepped to our spot by {:08X} ({:.0f} {:.0f} {:.0f}): ({:.0f},{:.0f},{:.0f}) -> ({:.0f},{:.0f},{:.0f}); {}", g_nudge->marker, g_nudge->delta.x,
				g_nudge->delta.y, g_nudge->delta.z, from.x, from.y, from.z, to.x, to.y, to.z, ControlsState());
			g_nudge.reset();
		}

		// What an NPC does to the world through furniture that only plays where that NPC really uses it. In a party
		// the NPCs' authority's game plays it; the others drive a replica that never takes the furniture, so its
		// effect never happens there. Helgen's tower: Alduin perches on DragonTowerHole01 (furniture,
		// ImpTowerWallCollapse01, an open/close graph) and bites the wall in; in an extra's game the wall stayed
		// whole, its collision too, and no one but the world host could jump from the tower top (m6a: an extra's
		// save of it, single-player, opened with "Open" to the graph and walked through). Each is applied once the
		// story's stage says it has happened, once per load of the reference's 3D. The collapse plays out over some
		// seconds (walked 8 s after "Open": a hole into the tower, not yet the rubble the jump climbs; 15 s: as the
		// single-player save's), so it starts with the bite (the server's PlayIdle of it is DragonAttack 40), as the
		// world host's does, not at 103.
		struct WorldEffect
		{
			RE::FormID   quest;
			std::uint16_t stage;
			RE::FormID   ref;
			const char*  event;
			const char*  what;
			std::uint16_t after;  // (r1082) a stage only reached once `stage` has run
		};
		constexpr WorldEffect kWorldEffects[] = {
			{ 0x000D0593, 40, 0x0006CF54, "Open", "Helgen's tower wall bitten in (MQ101DragonAttack 40)", 100 },
		};
		std::set<RE::FormID> g_effectsApplied;  // refs whose 3D has the effect now

		void ApplyWorldEffects()
		{
			// (r833: a puppet world host too, as a guest: PuppetRules.h WorldEffectWanted)
			const bool wanted = shieldkin::puppet::WorldEffectWanted(ServerRuns(), net::IsWorldHost(), g_hostPuppetSaid.load(),
				tune::Get("quests.worldEffects", 0.0f) != 0.0f);
			for (const auto& w : kWorldEffects) {
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(w.ref);
				if (!ref || !ref->Is3DLoaded()) {
					g_effectsApplied.erase(w.ref);  // (unloaded: its graph starts over when it loads again)
					continue;
				}
				auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(w.quest);
				if (!wanted || g_effectsApplied.contains(w.ref) || !quest ||
					!shieldkin::puppet::WorldEffectDue(gates::Get().worldEffectOnDone, StageDone(quest, w.stage), quest->GetCurrentStageID(), w.stage, w.after)) {
					continue;
				}
				const bool taken = ref->NotifyAnimationGraph(w.event);
				g_effectsApplied.insert(w.ref);
				logger::info("quests: {}: '{}' to {:08X}'s graph here ({})", w.what, w.event, w.ref, taken ? "taken" : "not taken: already so, or no graph");
			}
		}

		// A story choice that is also a way in: each option's side of Helgen Keep has its own load doors (the walk-in
		// passage and the double door), and going through one is how a single player chooses (the trigger inside sets
		// 210 or 220). In a party the vote chooses, and whoever went in by the other side's door is in a wing the
		// story has left: m6m, the host walked in by Ralof's passage (220 set here, so the vote opened), the party
		// chose Hadvar (210), and the host stayed in Ralof's wing behind its shut gate; Ralof's wing's fight trigger
		// (0010FDC2, needs 220 done, which it was in the host's game) set 270, whose Hadvar-path fragment sets the
		// trophy room's two Stormcloaks on the player in Hadvar's wing, and 280 (both of them dead) never came. So a
		// player who came in by a side the party didn't choose is put where the chosen side's door brings one in: once
		// the vote is decided, or on coming in by the wrong door after it.
		struct SideDoor
		{
			RE::FormID    quest;
			std::uint16_t stage;  // the option's stage
			RE::FormID    door;   // an exterior load door into its side (the first of each side is where a player is put)
		};
		constexpr SideDoor kSideDoors[] = {
			{ 0x0003372B, 210, 0x00025FB2 },  // MQ101 Hadvar: west walk-in passage -> (1664,6784)
			{ 0x0003372B, 210, 0x00091A00 },  //   west double door
			{ 0x0003372B, 220, 0x00025FAE },  // MQ101 Ralof: east walk-in passage -> (-384,5376)
			{ 0x0003372B, 220, 0x0005DF01 },  //   east double door
		};
		std::optional<SideDoor> g_cameBy;  // the side our player came into its cell by (the door's arrival spot)
		RE::FormID              g_cameCell = 0;

		const RE::DoorTeleportData* Arrival(RE::FormID a_door)
		{
			auto* door = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_door);
			auto* tp = door ? door->extraList.GetByType<RE::ExtraTeleport>() : nullptr;
			return tp ? tp->teleportData : nullptr;
		}

		void ApplySides()
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player ? player->GetParentCell() : nullptr;
			if (!ServerRuns() || !net::Enabled() || !cell || !cell->IsInteriorCell() || !player->Is3DLoaded()) {
				if (g_cameBy && (!cell || !cell->IsInteriorCell())) {
					g_cameBy.reset();  // (out again)
				}
				return;
			}
			const auto pos = player->GetPosition();
			if (!g_cameBy || g_cameCell != cell->GetFormID()) {
				g_cameBy.reset();
				for (const auto& s : kSideDoors) {
					const auto* at = Arrival(s.door);
					auto        linked = at ? at->linkedDoor.get() : nullptr;
					if (linked && linked->GetParentCell() == cell && pos.GetDistance(at->position) < 512.0f) {
						g_cameBy = s, g_cameCell = cell->GetFormID();
						logger::info("quests: came in by {:08X}, the side of {:08X} {} (at {:.0f} from its arrival)", s.door, s.quest, s.stage, pos.GetDistance(at->position));
						break;
					}
				}
				if (!g_cameBy) {
					return;
				}
			}
			std::optional<std::uint16_t> chosen;
			{
				std::scoped_lock l(g_lock);
				for (const auto& s : kSideDoors) {
					if (s.quest == g_cameBy->quest && g_chosen.contains({ s.quest, s.stage })) {
						chosen = s.stage;
						break;
					}
				}
			}
			if (!chosen || *chosen == g_cameBy->stage) {
				return;  // not decided yet, or our side
			}
			const auto it = std::find_if(std::begin(kSideDoors), std::end(kSideDoors), [&](const SideDoor& s) { return s.quest == g_cameBy->quest && s.stage == *chosen; });
			const auto* to = it != std::end(kSideDoors) ? Arrival(it->door) : nullptr;
			auto        linked = to ? to->linkedDoor.get() : nullptr;
			if (!linked || linked->GetParentCell() != cell) {
				logger::warn("quests: the party chose {:08X} {}, we came in by the other side; its door {:08X} doesn't lead here: left where we are", g_cameBy->quest, *chosen,
					it != std::end(kSideDoors) ? it->door : 0);
				g_cameBy.reset(), g_cameCell = 0;
				return;
			}
			// (each player on the way in from the arrival by their id (SideDoorRules.h), never behind it: m6v's three were all put on the one spot, the bodies
			// stacked where Hadvar's scene starts; then each was put a step further BACK into the way in, and mq-run round 29's
			// Freya (#3, 220 back) landed past the west passage's floor at (1664,6930,384), fell to z -5042 and came up on the
			// floor below, 2500 short of Hadvar for the rest of the leg. The arrival marker faces into the way on (the engine walks
			// one in along it): 0, 80, 160 FORWARD of it, a little above it so the body is never placed inside the floor.)
			const auto   at = sidedoor::ArrivalSpot(to->position.x, to->position.y, to->position.z, to->rotation.z, net::MyId());
			RE::NiPoint3 spot{ at[0], at[1], at[2] };
			player->SetPosition(spot, true);
			player->data.angle.z = to->rotation.z;
			logger::info("quests: the party chose {:08X} {}; we came in by the other side ({:08X}): moved to where {:08X} brings one in ({:.0f},{:.0f},{:.0f}) -> ({:.0f},{:.0f},{:.0f})",
				g_cameBy->quest, *chosen, g_cameBy->door, it->door, pos.x, pos.y, pos.z, spot.x, spot.y, spot.z);
			g_cameBy = *it;
		}

		// What an activation drives happens in the activating game only: a lever's activate children (XAPR) are
		// activated by the engine there, and nothing else tells the other games. Helgen Keep: Hadvar pulls the
		// NoPlayer levers (KeepLever1/2 at 265/268, the bridge's 000945B9 at 490) in the world host's game, where his
		// AI runs; their gates (00090A05, 000B35AF) and the bridge (000945B8, a raised bridge is a wall) moved only
		// there (docs/coop-hazards/MQ.md class 7). The driven things are two-state activators
		// (default2StateActivator: isOpen, SetOpen); so, after an activation by our player, or (in the world host's
		// game) by an NPC whose AI runs here, the state each of them settles in goes to every other game, which sets
		// it with the same script's SetOpen (a raised bridge lowered by SetOpen(false): ck_bridge, 2026-10-27).
		constexpr const char* kWorldNs = "shieldkin.world";
		constexpr const char* kTwoState = "default2StateActivator";

		struct Watched
		{
			std::optional<bool>                   sent;  // the state last told (none yet: the one before the activation)
			bool                                  before{};
			std::chrono::steady_clock::time_point until;
			char                                  cause{ 'p' };  // who used it here: 'p' our player, 'n' an NPC (the server refuses an NPC's undoing its own fact: world.rs/statepipe.rs authority_over)
		};
		std::map<RE::FormID, Watched> g_watched;  // game thread
		// Another game's states, kept until this game's matches: SetOpen on a reference whose 3D isn't loaded here
		// (the keep's gates, told while this player was still outside) may play nothing, so it's set (again) once
		// it's loaded and still differs. (server form id -> open)
		struct Wanted
		{
			bool                                  open{};
			std::chrono::steady_clock::time_point tried;
			bool                                  awaySaid{ false };  // (r940) "while away here" logged, once per want
		};
		std::map<RE::FormID, Wanted> g_wanted;  // under g_lock
		// (r513) the server's latest word on each two-state (server form id -> open, when heard): every SetOpen heard (our own echo is the
		// ledger's too: the server accepted it), every act2 fact. A reference that loads (again) showing otherwise has that put on before its
		// first reading is a baseline (PuppetRules.h TwoWatchStep): the save's value is not a change (leg 08, r508).
		std::map<std::uint32_t, std::pair<bool, std::chrono::steady_clock::time_point>> g_twoHeld;  // under g_lock
		void HoldTwo(std::uint32_t a_serverForm, bool a_open)  // g_lock held
		{
			if (g_twoHeld.size() < 8192 || g_twoHeld.contains(a_serverForm)) {
				g_twoHeld[a_serverForm] = { a_open, std::chrono::steady_clock::now() };
			}
		}

		// Where each two-state activator seen moving is going (sk::net::state::TwoStateHeading): its isOpen flips only when its animation ends.
		std::mutex                                            g_headingLock;
		std::map<RE::FormID, sk::net::state::TwoStateHeading> g_heading;  // under g_headingLock

		// A two-state activator's state as shown: isOpen, or while its SetOpen plays ("busy") the value it is going to (none: not one, or its
		// script isn't bound).
		struct TwoStateSeen
		{
			bool shown{};  // isOpen, or while its SetOpen plays the value it is going to
			bool busy{};   // its script is "busy": it is moving (round 286)
		};
		std::optional<TwoStateSeen> TwoStateRead(RE::TESObjectREFR* a_ref)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			auto* policy = vm ? vm->GetObjectHandlePolicy() : nullptr;
			if (!a_ref || !policy) {
				return std::nullopt;
			}
			const auto handle = policy->GetHandleForObject(static_cast<RE::VMTypeID>(a_ref->GetFormType()), a_ref);
			RE::BSTSmartPointer<RE::BSScript::Object> obj;
			// (bound by its own script's name: Helgen Keep's bridge 000945B8 is a dunCGdefault2StateActivator, which
			// extends it, and was never seen here as one: m6ae, m6af, m6ai's bridge told nowhere)
			if (!handle) {
				return std::nullopt;
			}
			for (const char* name : { kTwoState, "dunCGdefault2StateActivator", "DLC1_2StateActivatorWithGlobal" }) {
				if (vm->FindBoundObject(handle, name, obj) && obj) {
					break;
				}
				obj.reset();
			}
			if (!obj) {
				return std::nullopt;
			}
			const auto* v = obj->GetProperty("isOpen");
			if (!v || !v->IsBool()) {
				return std::nullopt;
			}
			std::string st = obj->currentState.c_str();
			std::transform(st.begin(), st.end(), st.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
			const bool       busy = st == "busy";
			std::scoped_lock l(g_headingLock);
			if (!busy) {
				g_heading.erase(a_ref->GetFormID());
				return TwoStateSeen{ v->GetBool(), false };
			}
			return TwoStateSeen{ g_heading[a_ref->GetFormID()].Shown(v->GetBool(), true, std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count()), true };
		}
		std::optional<bool> TwoStateOpen(RE::TESObjectREFR* a_ref)
		{
			const auto r = TwoStateRead(a_ref);
			return r ? std::optional<bool>(r->shown) : std::nullopt;
		}

		// (round 286) our own SetOpen calls, by server form: the value and when (sk::net::state::TwoStateApply: one on its way is never repeated)
		std::map<std::uint32_t, std::pair<bool, std::chrono::steady_clock::time_point>> g_setOpenAt;  // under g_lock

		// Every two-state activator loaded near our player, as last seen here: one that changes with no activation of
		// ours watched and not as another game told is the story's or an NPC's doing in this game, and goes to the
		// others too (m6af: 490's NoPlayer lever was used in both extras' games, by Hadvar replicas taking the lever
		// as furniture as his AI did in the host's; their bridges came down, 490 was set from theirs first, and the
		// host's Hadvar left the lever before using it: the host's bridge stayed up for good).
		std::map<RE::FormID, bool>                                  g_twoSeen;
		std::map<RE::FormID, std::chrono::steady_clock::time_point> g_setAsTold;
		std::chrono::steady_clock::time_point                       g_twoAt;
		RE::FormID                                                  g_twoCell = 0;
		std::chrono::steady_clock::time_point                       g_twoCellAt;  // (r513) when g_twoCell last changed
		std::set<RE::FormID>                                        g_twoHere;    // (r513) read in the last scan
		std::map<RE::FormID, std::chrono::steady_clock::time_point> g_twoLoadAt;  // (r513) when each was first read since its 3D loaded
		int                                                         g_unpromptedLogs = 0;
		// (r513) activate children of our player's activation that a strict server resolves: when (local form id), game thread
		std::map<RE::FormID, std::chrono::steady_clock::time_point> g_serverChild;

		void ScanTwoStates()
		{
			const auto now = std::chrono::steady_clock::now();
			if (now - g_twoAt < std::chrono::seconds(1) || !net::Enabled() || !ServerRuns() || statepipe::Owns(sk::net::state::Cls::kAct2)) {
				return;
			}
			g_twoAt = now;
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player ? player->GetParentCell() : nullptr;
			if (!cell || !player->Is3DLoaded()) {
				return;
			}
			if (cell->GetFormID() != g_twoCell) {  // (a new place: what's here now is where it starts)
				g_twoCell = cell->GetFormID();
				g_twoCellAt = now;
				g_twoSeen.clear();
			}
			std::erase_if(g_setAsTold, [&](const auto& kv) { return now - kv.second > std::chrono::seconds(10); });
			const bool strict = g_worldStrictSaid.load();
			std::set<RE::FormID> here;  // (r513) loaded and read this scan: one missing from the last scan just loaded (again)
			RE::TES::GetSingleton()->ForEachReferenceInRange(player, 6000.0f, [&](RE::TESObjectREFR* r) {
				auto* base = r ? r->GetBaseObject() : nullptr;
				if (!base || !base->Is(RE::FormType::Activator) || !r->Is3DLoaded() || r->IsDisabled()) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const auto read = TwoStateRead(r);
				if (!read) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const auto id = r->GetFormID();
				here.insert(id);
				if (!g_twoHere.contains(id)) {
					g_twoLoadAt[id] = now;  // (its 3D loaded since the last scan: what it shows is the save's or a leftover)
				}
				if (gates::Get().act2Settle && TwoStateQuiet(r)) {
					return RE::BSContainer::ForEachResult::kContinue;  // (round 286: moving, or a told value being put on: read again once it rests)
				}
				const bool open = read->shown;
				const auto form = ToServer(id);
				const auto la = g_twoLoadAt.find(id);
				const auto loadAt = (std::max)(g_twoCellAt, la != g_twoLoadAt.end() ? la->second : g_twoCellAt);
				const double sinceLoad = std::chrono::duration<double>(now - loadAt).count();
				const auto seen = g_twoSeen.find(id);
				std::optional<bool> held;
				bool told = g_setAsTold.contains(id) || g_watched.contains(id);
				{
					std::scoped_lock l(g_lock);
					if (const auto w = g_wanted.find(form); w != g_wanted.end()) {
						held = w->second.open;
						told = true;
					} else if (const auto h = g_twoHeld.find(form); h != g_twoHeld.end()) {
						held = h->second.first;
					}
				}
				const auto step = shieldkin::puppet::TwoWatchStep(seen == g_twoSeen.end() ? std::nullopt : std::optional<bool>(seen->second), open, held,
					sinceLoad, told, strict);
				switch (step) {
				case shieldkin::puppet::TwoWatch::kSame:
					break;
				case shieldkin::puppet::TwoWatch::kApplyHeld:
					{
						// (r513) the server's value goes on before this reading is a baseline: what the save showed is not a change
						std::scoped_lock l(g_lock);
						if (const auto w = g_wanted.find(form); w == g_wanted.end() || w->second.open != *held) {
							g_wanted[form] = Wanted{ *held, {} };
							logger::info("quests: {:08X} loaded here {} ({:.1f} s after its load), the server's is {}: put on, no report", id, open ? "open" : "shut", sinceLoad,
								*held ? "open" : "shut");
						}
					}
					break;
				case shieldkin::puppet::TwoWatch::kBaseline:
				case shieldkin::puppet::TwoWatch::kQuiet:
					g_twoSeen[id] = open;
					break;
				case shieldkin::puppet::TwoWatch::kUnprompted:
					g_twoSeen[id] = open;
					if (g_unpromptedLogs < 200) {
						++g_unpromptedLogs;
						logger::info("quests: {:08X} {} here with no activation of ours: not told (the server is strict: it refuses a causer-less report)", id,
							open ? "open" : "shut");
					}
					break;
				case shieldkin::puppet::TwoWatch::kReport:
					{
						g_twoSeen[id] = open;
						sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, kWorldNs, "SetOpen", std::format("{:08X} {}", form, open ? 1 : 0) };
						net::SendReliable(sk::net::Encode(m));
						logger::info("quests: {:08X} {} here (the story's or an NPC's doing, no activation of ours): told the others", id, open ? "open" : "shut");
					}
					break;
				}
				return RE::BSContainer::ForEachResult::kContinue;
			});
			std::erase_if(g_twoSeen, [&](const auto& kv) { return !here.contains(kv.first); });  // (unloaded: its next load is a first reading)
			std::erase_if(g_twoLoadAt, [&](const auto& kv) { return !here.contains(kv.first); });
			g_twoHere = std::move(here);
		}

		void Watch(RE::TESObjectREFR* a_ref, char a_cause)
		{
			if (const auto open = TwoStateOpen(a_ref)) {
				auto& w = g_watched[a_ref->GetFormID()];
				if (w.until < std::chrono::steady_clock::now()) {
					w = Watched{ std::nullopt, *open, {}, a_cause };
				} else if (a_cause == 'p') {
					w.cause = 'p';  // (our player used it too: a player's)
				}
				w.until = std::chrono::steady_clock::now() + std::chrono::seconds(20);
			}
		}

		struct ActivateSink final : RE::BSTEventSink<RE::TESActivateEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESActivateEvent* a_event, RE::BSTEventSource<RE::TESActivateEvent>*) override
			{
				if (!a_event || !a_event->objectActivated || !a_event->actionRef || !ServerRuns() || !net::Enabled() || statepipe::Owns(sk::net::state::Cls::kAct2)) {
					return RE::BSEventNotifyControl::kContinue;  // (with the state pipeline: its scan tells them, attributed once)
				}
				auto*      by = a_event->actionRef.get();
				auto*      player = RE::PlayerCharacter::GetSingleton();
				auto*      what = a_event->objectActivated.get();
				// An NPC's use here: the world host's AI, or a story NPC whose package ran in this game where the party
				// is (m6ae: Hadvar used the NoPlayer bridge lever 000945B9 in Freya's game, ahead of the host; 490 was
				// set for everyone, so the host's KeepScene4A skipped "Friend uses lever to lower bridge", and the host's
				// bridge stayed up with the host and Hadvar at its near end). What's told is the state it left, so the
				// same use in two games tells the same thing.
				// ([Experimental] HostNpcDoorsOwnOnly, mq-run round 36) only an NPC this engine runs: never a replica (another game's) nor a
				// server-driven puppet. Leg 0 e4d3ce3b (batch-1125-0338): Bjorn's and Freya's replica of the host's Hadvar was put on the
				// keep's pull chain 00090A06 by the puppet's seat activation (Npcs.cpp), the chain's script opened gate 00090A05 in both games
				// and they told it at 04:37:10, 9 s before the server's MQ101 265; the players walked through the stage-267 trigger box behind
				// the gate before its prerequisite stage was done, 267 was never set and the keep's scene waited on GetStageDone 267 for good.
				const bool runsHere = by->As<RE::Actor>() && !npcs::IsReplica(by) && !npcs::IsServerDriven(by);
				// (r940, NoHostWords) ... and with the key on no game at all: an NPC's use is the server's, whoever hosts
				const bool noHost = gates::Get().noHostWords;
				const bool npc = by != player && by->As<RE::Actor>() && !avatars::IsBody(by) &&
				                 shieldkin::puppet::TellsNpcUse(noHost, !noHost && (net::IsWorldHost() || (what && what->Is3DLoaded())), runsHere, gates::Get().hostNpcDoorsOwnOnly);
				const bool ours = by == player || npc;
				if (!ours || !what) {
					return RE::BSEventNotifyControl::kContinue;
				}
				const char cause = by == player ? 'p' : 'n';
				Watch(what, cause);
				if (auto* kids = what->extraList.GetByType<RE::ExtraActivateRefChildren>()) {
					// (r513, round 508b) a strict server resolves this activation itself (its OnActivate, the children's flips as act2 facts to
					// every game): our engine's own children walk still runs here, but the child is not watched nor told, and once the server's
					// fact has landed it is put on over the walk (TellWorldStates, PuppetRules.h ChildRearm): no double flip
					const bool watchKids = shieldkin::puppet::WatchChild(g_worldStrictSaid.load());
					for (auto* k : kids->children) {
						auto* child = k ? k->activateRef.get().get() : nullptr;
						if (!child) {
							continue;
						}
						if (watchKids) {
							Watch(child, cause);
						} else if (g_serverChild.size() < 256) {
							g_serverChild[child->GetFormID()] = std::chrono::steady_clock::now();
							logger::info("quests: {:08X} is a child of {:08X} ({}): the server resolves it, its act2 fact is the state here", child->GetFormID(),
								what->GetFormID(), cause == 'p' ? "our pull" : "an NPC's use");
						}
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		} g_activateSink;

		void TellWorldStates()
		{
			const auto now = std::chrono::steady_clock::now();
			for (auto it = g_watched.begin(); it != g_watched.end();) {
				auto*      ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(it->first);
				const auto open = TwoStateOpen(ref);
				auto&      w = it->second;
				if (open && *open != w.sent.value_or(w.before)) {
					w.sent = *open;
					const auto form = ToServer(it->first);
					sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, kWorldNs, "SetOpen", std::format("{:08X} {} {}", form, *open ? 1 : 0, w.cause) };
					net::SendReliable(sk::net::Encode(m));
					logger::info("quests: {:08X} {} here after an activation ({}): told the others", it->first, *open ? "open" : "shut", w.cause == 'p' ? "ours" : "an NPC's");
				}
				it = now > w.until ? g_watched.erase(it) : std::next(it);
			}
			std::erase_if(g_serverChild, [&](const auto& kv) { return now - kv.second > std::chrono::seconds(30); });
			for (const auto& [child, at] : g_serverChild) {
				auto*      ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(child);
				const auto read = ref && ref->Is3DLoaded() ? TwoStateRead(ref) : std::nullopt;
				if (!read) {
					continue;
				}
				const auto       form = ToServer(child);
				std::scoped_lock l(g_lock);
				const auto       h = g_twoHeld.find(form);
				const auto       held = h != g_twoHeld.end() ? std::optional<bool>(h->second.first) : std::nullopt;
				if (shieldkin::puppet::ChildRearm(held, h != g_twoHeld.end() && h->second.second >= at, read->shown, read->busy) &&
					(!g_wanted.contains(form) || g_wanted[form].open != *held)) {
					g_wanted[form] = Wanted{ *held, {} };
					logger::info("quests: {:08X} {} here after our engine's children walk, the server's act2 says {}: put on", child, read->shown ? "open" : "shut",
						*held ? "open" : "shut");
				}
			}
			const auto sinceLoadOf = [&](std::uint32_t a_serverForm) {
				const auto la = g_twoLoadAt.find(ToLocal(a_serverForm));
				return la == g_twoLoadAt.end() ? 1e9 : std::chrono::duration<double>(now - (std::max)(la->second, g_twoCellAt)).count();
			};
			std::vector<std::pair<RE::FormID, bool>> again;
			std::vector<std::uint32_t>               snaps;
			std::set<std::uint32_t>                  notHere;  // (OpenOnAttach) told of, not loaded here by the rule: nothing is called on them
			{
				std::scoped_lock l(g_lock);
				if (gates::Get().openOnAttach) {
					// (round 372, OpenOnAttachRules.h) loaded here = 3D and its cell attached; each arrival puts the fact on once
					namespace oa = shieldkin::openattach;
					const double     nowS = Seconds();
					std::scoped_lock fl(g_twoFactLock);
					for (auto& [form, f] : g_twoFact) {
						auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(ToLocal(form));
						auto* cell = ref ? ref->GetParentCell() : nullptr;
						f.track.Look(ref && ref->Is3DLoaded(), cell && cell->IsAttached(), nowS);
						if (f.track.Checking()) {
							const auto read = f.track.Here() ? TwoStateRead(ref) : std::nullopt;
							const auto act = f.track.Decide(read ? std::optional<bool>(read->shown) : std::nullopt, read && read->busy, f.open, nowS);
							if (act == oa::Act::kSetOpen && !g_wanted.contains(form)) {
								g_wanted[form] = Wanted{ f.open, {} };
								logger::info("quests: {:08X} arrived here {}, the server says {}: wanted so", form, f.open ? "shut" : "open", f.open ? "open" : "shut");
							} else if (act == oa::Act::kSnap) {
								snaps.push_back(form);
							}
						}
						if (!f.track.Ready(nowS)) {
							notHere.insert(form);
						}
					}
				}
				for (auto it = g_wanted.begin(); it != g_wanted.end();) {
					if (!it->second.awaySaid && notHere.contains(it->first)) {
						it->second.awaySaid = true;
						logger::info("quests: {:08X} told {} while away here: shown when it arrives (OpenOnAttach)", it->first, it->second.open ? "open" : "shut");
					}
					auto*      ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(ToLocal(it->first));
					if (!ref) {
						unresolved::Ref("state set act2", it->first, unresolved::kPlaced, "held, set once it is here");
					}
					const auto read = ref && ref->Is3DLoaded() && !notHere.contains(it->first) ? TwoStateRead(ref) : std::nullopt;
					const auto open = read ? std::optional<bool>(read->shown) : std::nullopt;
					if (read && gates::Get().act2Settle) {
						// (round 286) acked once shown or heading there; nothing called while it moves the other way or our SetOpen is on its way
						const auto ap = g_setOpenAt.find(it->first);
						const auto since = ap != g_setOpenAt.end() && ap->second.first == it->second.open ?
						                       std::optional<double>(std::chrono::duration<double>(now - ap->second.second).count()) :
						                       std::nullopt;
						const auto step = sk::net::state::TwoStateApply(it->second.open, read->shown, read->busy, since);
						if (step == sk::net::state::TwoStateStep::kDone && !shieldkin::puppet::WantedDone(true, true, sinceLoadOf(it->first))) {
							++it;  // (r513) shown, but inside its load's settle: held (its cell's setup may still put the save's on)
							continue;
						}
						if (step == sk::net::state::TwoStateStep::kDone) {
							logger::info("quests: {:08X} is {} here as told{}", it->first, read->shown ? "open" : "shut", read->busy ? " (moving there: acked)" : "");
							g_setAsTold[ToLocal(it->first)] = now;
							g_setOpenAt.erase(it->first);
							it = g_wanted.erase(it);
							continue;
						}
						if (step == sk::net::state::TwoStateStep::kSetOpen) {
							it->second.tried = now;
							g_setOpenAt[it->first] = { it->second.open, now };
							again.emplace_back(it->first, it->second.open);
						}
						++it;
						continue;
					}
					if (shieldkin::puppet::WantedDone(open.has_value(), open && *open == it->second.open, sinceLoadOf(it->first))) {
						logger::info("quests: {:08X} is {} here as told", it->first, *open ? "open" : "shut");
						g_setAsTold[ToLocal(it->first)] = now;
						it = g_wanted.erase(it);
						continue;
					}
					if (open && now - it->second.tried > std::chrono::seconds(6)) {
						it->second.tried = now;
						again.emplace_back(it->first, it->second.open);
					}
					++it;
				}
			}
			for (auto [form, open] : again) {
				EngineCmd c;
				c.native = std::string(kTwoState) + ".SetOpen";
				c.target = form;
				sk::net::CmdArg a;
				a.kind = sk::net::CmdArg::Kind::kBool, a.i = open;
				c.args.push_back(a);
				logger::info("quests: {:08X} loaded here, not yet {}: SetOpen({})", form, open ? "open" : "shut", open);
				OnCommand(std::move(c));
			}
			for (const auto form : snaps) {
				// (round 372) its script says what the server says, but its 3D was kept through our absence (no OnLoad): its script's own
				// load-time SetDefaultState shows it (isOpen: startOpenAnim, else closeAnim), once per arrival
				EngineCmd c;
				c.native = std::string(kTwoState) + ".SetDefaultState";
				c.target = form;
				logger::info("quests: {:08X} arrived here with its 3D kept, its script as the server says: SetDefaultState (shown so)", form);
				OnCommand(std::move(c));
			}
		}

		// The VM's own errors in our log (Papyrus.0.log is off in the games): a native the bridge ran that refused is otherwise "0 failed". Capped: a broken mod can spam.
		class PapyrusLog : public RE::BSTEventSink<RE::BSScript::LogEvent>
		{
		public:
			RE::BSEventNotifyControl ProcessEvent(const RE::BSScript::LogEvent* a_event, RE::BSTEventSource<RE::BSScript::LogEvent>*) override
			{
				if (a_event && a_event->errorMsg && static_cast<int>(a_event->severity) >= 2 && std::string_view(a_event->errorMsg).find("Unable to bind") == std::string_view::npos && _n < 300) {
					++_n;
					logger::info("papyrus: ({}) {}", static_cast<int>(a_event->severity), a_event->errorMsg);
				}
				return RE::BSEventNotifyControl::kContinue;
			}

		private:
			std::atomic<int> _n{ 0 };
		};
		PapyrusLog g_papyrusLog;

		// This game doesn't run stage fragments of quests the server runs.
		struct DispatchHook
		{
			static bool thunk(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_class, const RE::BSFixedString& a_fn,
				RE::BSScript::IFunctionArguments* a_args, RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor>& a_result)
			{
				grants::NoteFragment(a_class.c_str());  // (which quest's stage fragment is running: whose effects on the player are story grants)
				// (Dev: [Tune] quests.localFragments=1 runs them here as well, to compare against the server's run.)
				if (StartsWithI(a_class.c_str(), "SF_") && g_sceneFragments++ < 400) {  // which scene phases ran (diagnosing stuck scenes)
					logger::info("quests: scene fragment {}.{}", a_class.c_str(), a_fn.c_str());
					watchdog::Story(std::format("scene fragment {}.{}", a_class.c_str(), a_fn.c_str()));
				}
				// [Tune] quests.localFragment=N runs only Fragment_N here as well (bisecting).
				const float only = tune::Get("quests.localFragment", 0.0f);
				const float also = tune::Get("quests.localFragment2", 0.0f);
				const auto  is = [&](float n) { return n > 0.0f && std::string_view(a_fn.c_str()) == std::format("Fragment_{}", static_cast<int>(n)); };
				const bool  local = tune::Get("quests.localFragments", 0.0f) != 0.0f || is(only) || is(also);
				// The world host's game runs them itself (the server decides the stages and mirrors their effects
				// to everyone else); the other games don't.
				// A story choice's fragment waits for the party's vote, in every game (the script's class name ends with
				// its quest's form id: QF_MQ101_0003372B).
				if (ServerRuns() && StartsWithI(a_class.c_str(), "QF_") && StartsWithI(a_fn.c_str(), "Fragment_")) {
					std::scoped_lock l(g_lock);
					const std::string_view cls(a_class.c_str());
					for (auto& [key, stage] : g_decisionFragments) {
						const auto suffix = std::format("{:08X}", key.first);
						if (EqualsI(a_fn.c_str(), key.second) && cls.size() >= 8 && EqualsI(cls.substr(cls.size() - 8), suffix) && !g_chosen.contains({ key.first, stage })) {
							logger::info("quests: {}.{} waits for the party's choice", a_class.c_str(), a_fn.c_str());
							if (a_result) {
								mainthread::Post("quests.fragmentWaits", mainthread::Kind::kWorld, [cb = a_result] { (*cb)(RE::BSScript::Variable{}); });
							}
							return true;
						}
					}
				}
				// A line the server says: its fragment ran on the server (talk.rs), so it runs in no game -- the read-along's Papyrus Say
				// in the other games would run it again (a TopicInfo's script, TIF__<id> or <plugin>_TIF__<id>; a form's handle is its type
				// and form id, the id in the low 32 bits).
				if (StartsWithI(a_fn.c_str(), "Fragment_") && !local) {
					std::string cls(a_class.c_str());
					std::transform(cls.begin(), cls.end(), cls.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
					const auto id = static_cast<RE::FormID>(a_handle & 0xFFFFFFFFull);
					if (cls.find("tif__") != std::string::npos && RE::TESForm::LookupByID<RE::TESTopicInfo>(id) && talk::ServerRanLine(id)) {
						static std::atomic<int> s_said{ 0 };
						if (s_said++ < 50) {
							logger::info("quests: {}.{} (the line {:08X}) ran on the server, not here", a_class.c_str(), a_fn.c_str(), id);
						}
						if (a_result) {
							mainthread::Post("quests.lineOnServer", mainthread::Kind::kWorld, [cb = a_result] { (*cb)(RE::BSScript::Variable{}); });
						}
						return true;
					}
				}
				// (SceneFragsServer: a scene's and a package's fragments too, and in the world host's game as well: the server's scenes and packages
				// run them, so a game's engine playing the same scene never reports its phase-end SetStage first: round 32's 240/255 16 s early)
				// A quest's stage fragment (QF_) still runs in the world host's game with the switch on: the server sends a reported stage's
				// commands to every game but the world host's (main.rs story_outcome: `id == host && !outcome_to_host`), which runs them here.
				// Round 73: dropping QF_ in the host as well left the host's new game at the main menu on every SceneFragsServer=1 launch of
				// legs 0 and 4 (MQ101 0's 20 commands, "MQ101 0 first reached by #1's report", reached Freya, never the host: 8 turns).
				// (mq-run round 307, ServerScenes) a scene fragment of a server quest's scene runs on the server only, in every game (the world
				// host's too): this game's copy of the scene only shows (PuppetRules.h DropFragment, r482). Round 296: the games' saved
				// MQ301DragonAttackScene's Fragment_11 flew Odahviing; round 300: the host's own council fragment set MQ302 120 42 s early.
				// (r482) one rule for QF_/SF_/PF_ (PuppetRules.h DropFragment): a fragment of a quest the server runs runs on the server only;
				// one of a quest it does not run (an ambient scene, a side quest's or an ownerless package) runs here as before. The quest set is
				// the server's stage ledger (story::AuthorityStages) and the stages it set (QuestServers): no new message.
				const auto kind = shieldkin::puppet::FragmentKind(a_class.c_str());
				if (kind != shieldkin::puppet::FragKind::kOther && ServerRuns() && StartsWithI(a_fn.c_str(), "Fragment_") && !local) {
					const auto&   g = gates::Get();
					const bool    host = net::IsWorldHost();
					std::uint32_t form = 0, quest = 0;  // (the scene's or package's form, server numbering; its quest)
					if (kind == shieldkin::puppet::FragKind::kStage) {
						quest = shieldkin::puppet::QuestOfFragmentClass(a_class.c_str());
					} else if (kind == shieldkin::puppet::FragKind::kScene) {
						form = SceneOfFragmentClass(a_class.c_str());
						const auto* sc = form ? RE::TESForm::LookupByID<RE::BGSScene>(ToLocal(form)) : nullptr;
						quest = sc && sc->parentQuest ? ToServer(sc->parentQuest->GetFormID()) : 0u;
					} else {
						form = SceneOfFragmentClass(a_class.c_str());  // (PF_<editor id>_<package form>: the same 8-hex tail)
						const auto* pk = form ? RE::TESForm::LookupByID<RE::TESPackage>(ToLocal(form)) : nullptr;
						quest = pk && pk->ownerQuest ? ToServer(pk->ownerQuest->GetFormID()) : 0u;
						if (g_packageFragments++ < 400) {  // (as the scene fragment line: the gym's no_scene_fragment_run pairs each with its drop)
							logger::info("quests: package fragment {}.{}", a_class.c_str(), a_fn.c_str());
						}
					}
					bool heard = false;
					{
						std::scoped_lock sl(g_sceneLock);
						heard = g_sceneHeard;
					}
					shieldkin::puppet::Fragment f{};
					f.kind = kind;
					f.serverRuns = true;
					f.worldHost = host;
					f.questServers = quest && QuestServers(quest, story::AuthorityStages());
					f.sceneStream = heard;
					f.serverScenes = g.serverScenes;
					f.sceneFragsServer = g.sceneFragsServer;
					f.hostPuppetSaid = g_hostPuppetSaid.load();
					f.noHostWords = g.noHostWords;
					const bool drop = shieldkin::puppet::DropFragment(f);
					const auto noun = shieldkin::puppet::FragmentNoun(kind);
					if (kind == shieldkin::puppet::FragKind::kStage) {
						// a server quest's stage fragment: a line before the verdict in every game, and the verdict, so the gym sees one the host
						// ran (before the server's host_puppet word; round 331's mode line kept for the host)
						if (f.questServers && g_stageFragments++ < 400) {
							logger::info("quests: stage fragment {}.{}", a_class.c_str(), a_fn.c_str());
							if (drop) {
								logger::info("quests: {}.{} (stage of {:08X}) is the server's stage's: not run here", a_class.c_str(), a_fn.c_str(), quest);
							}
						}
						if (host && shieldkin::puppet::HostPuppetMode(f.hostPuppetSaid) && g_hostDropped++ < 200) {
							logger::info("quests: host puppet: {}.{} ({:08X}) {}", a_class.c_str(), a_fn.c_str(), quest,
								!drop ? "is the engine's own start (the server has no stage of it): run here" :
								f.questServers ? "is the server's: not run here" : "is of a quest the server has not named: not run here either (NoHostWords)");
						}
						if (drop && !f.questServers && g_dropped++ < 50) {  // (a guest's, of a quest the server has no line for: as before r482)
							logger::info("quests: {}.{} runs on the server, not here", a_class.c_str(), a_fn.c_str());
						}
					} else if (drop && (kind == shieldkin::puppet::FragKind::kScene ? g_sceneFragsDropped++ : g_packageFragsDropped++) < 400) {
						// (r479: as many as the `scene fragment` / `package fragment` lines above, so the gym's no_scene_fragment_run pairs each)
						logger::info("quests: {}.{} ({} {:08X} of {:08X}) is the server's {}'s: not run here ({})", a_class.c_str(), a_fn.c_str(), noun, form,
							quest, noun, f.sceneFragsServer ? "SceneFragsServer" : "ServerScenes");
					}
					if (drop) {
						// The engine waits to hear the fragment finished (a quest's startup, and the scenes that begin with it, wait on it):
						// answer as a finished fragment would, on the next frame (a script's callback: the main thread).
						if (a_result) {
							mainthread::Post("quests.fragmentOnServer", mainthread::Kind::kWorld, [cb = a_result] { (*cb)(RE::BSScript::Variable{}); });
						}
						return true;
					}
				}
				return func(a_vm, a_handle, a_class, a_fn, a_args, a_result);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
	}

	// ---- (r747, ServerTriggers; productionized by r760) a trigger volume the server runs alone: this game's own copy of it never fires ------
	// The server runs the story's trigger volumes from every player's pose and its NPC bodies (server-rs storytrig.rs), and names at our join
	// the ones that are its alone (`shieldkin.trig hold`: a box whose script sets a stage or switches an enable state, storytrig.rs
	// `server_alone`). This game's engine ran them too: batch-1214-0224 stall-mq204-81-activate, 000B39C6 (defaultSetStageTrigSCRIPT,
	// disableWhenDone) disabled itself and set MQ204 82 in Freya's and Bjorn's games at their own entries while the server's party gate held its
	// copy 11.2 s for the whole party (r744 NOTES cause B; OnWorldRef never watches a trigger, so nothing put it back). The
	// engine's TESTriggerEnterEvent / TESTriggerLeaveEvent for a listed volume and a body the server tests is stopped by a sink prepended before
	// the VM's (SkyrimVR.exe: the trap listener's queue 0x1403B6890 sends them through ScriptEventSourceHolder +0x1028 / +0x1080; SkyrimVM's
	// sinks 0x140964C40 / 0x140964DD0 turn them into OnTriggerEnter / OnTriggerLeave on the volume's scripts, then RelayEvent to its aliases'):
	// its scripts and its aliases' never hear it, so it neither changes its own state nor sets a stage here. The server's firing is the one
	// that counts and every game is told its outcome (the stage, the enable fact).
	namespace
	{
		std::mutex                    g_trigLock;
		sk::net::state::TrigHoldSet   g_trigWhole;  // (r955, under g_trigLock) of g_trigHold, the volumes whose every body is the server's (the weapon racks)
		sk::net::state::TrigHoldSet   g_trigHold;  // (under g_trigLock) the server's list, server numbering; cleared at each Welcome
		std::atomic<std::uint64_t>    g_trigDropped{ 0 };
		std::atomic<int>              g_trigSaid{ 0 };

		// The engine's event (CommonLib only declares TESTriggerEnterEvent / TESTriggerLeaveEvent): the sender (0x1403B98E0 / 0x1403B9980) passes
		// {volume, action reference}; SkyrimVM's sink takes [0] for the handle's object and [1] for akActionRef.
		struct TriggerEvent
		{
			RE::NiPointer<RE::TESObjectREFR> volume;
			RE::NiPointer<RE::TESObjectREFR> actionRef;
		};

		sk::net::state::TrigBody BodyOf(RE::TESObjectREFR* a_ref)
		{
			using B = sk::net::state::TrigBody;
			auto* a = a_ref ? a_ref->As<RE::Actor>() : nullptr;
			if (!a) {
				return B::kThing;
			}
			if (a == RE::PlayerCharacter::GetSingleton()) {
				return B::kOurPlayer;
			}
			if (avatars::IsBody(a)) {
				return B::kPlayerBody;
			}
			if (a->IsDead()) {
				return B::kDeadActor;
			}
			return a->GetFormID() >= 0xFF000000 ? B::kCreatedActor : B::kNpc;
		}

		constexpr std::string_view BodyName(sk::net::state::TrigBody a_b)
		{
			using B = sk::net::state::TrigBody;
			return a_b == B::kOurPlayer ? "our player" : a_b == B::kPlayerBody ? "another player's body" : a_b == B::kNpc ? "a placed NPC" : "another body";
		}

		// (the event's thread: the trap listener's, as the VM's own sink) is this crossing the server's alone?
		bool OwnTriggerStopped(const TriggerEvent* a_e, bool a_enter)
		{
			if (!a_e || !ServerRuns()) {
				return false;
			}
			auto* vol = a_e->volume.get();
			if (!vol) {
				return false;
			}
			const auto form = ToServer(vol->GetFormID());
			bool       listed = false, npcs = false, whole = false;
			{
				std::scoped_lock l(g_trigLock);
				listed = g_trigHold.Has(form);
				npcs = g_trigHold.Npcs();
				whole = gates::Get().ownRackTriggersStop && g_trigWhole.Has(form);
			}
			if (!listed) {
				return false;
			}
			auto*      by = a_e->actionRef.get();
			const auto body = BodyOf(by);
			if (!sk::net::state::DropOwnTrigger(true, listed, npcs, body, whole)) {
				return false;
			}
			++g_trigDropped;
			if (g_trigSaid++ < 300) {
				logger::info("quests: trigger {:08X} {} by {:08X} ({}): its own script not run here, the server runs it (ServerTriggers, r747; {} so far)", form,
					a_enter ? "entered" : "left", by ? by->GetFormID() : 0u, BodyName(body), g_trigDropped.load());
			}
			return true;
		}

		class TrigSink final :
			public RE::BSTEventSink<RE::TESTriggerEnterEvent>,
			public RE::BSTEventSink<RE::TESTriggerLeaveEvent>
		{
		public:
			RE::BSEventNotifyControl ProcessEvent(const RE::TESTriggerEnterEvent* a_event, RE::BSTEventSource<RE::TESTriggerEnterEvent>*) override
			{
				return OwnTriggerStopped(reinterpret_cast<const TriggerEvent*>(a_event), true) ? RE::BSEventNotifyControl::kStop : RE::BSEventNotifyControl::kContinue;
			}
			RE::BSEventNotifyControl ProcessEvent(const RE::TESTriggerLeaveEvent* a_event, RE::BSTEventSource<RE::TESTriggerLeaveEvent>*) override
			{
				return OwnTriggerStopped(reinterpret_cast<const TriggerEvent*>(a_event), false) ? RE::BSEventNotifyControl::kStop : RE::BSEventNotifyControl::kContinue;
			}
		};
		TrigSink g_trigSink;

		// (r888, 12-20, [Experimental] OwnSetupScriptsStop; docs/design/object-scripts.md section 4) the server runs every placed reference's
		// cell setup (OnLoad, OnCellAttach, OnCellLoad: sk-papyrus host.rs `cell_load_except`) and sends its calls to every game; once it said
		// so (`shieldkin.setup runs 1`, at each join), this game's VM drops its own copy of those events (SetupRules.h DropOwnSetup), so a
		// critter spawner, a dust drop, a trap lever's Activate or a rack's enables run once, the server's, not once more here.
		std::atomic<bool> g_setupServer{ false };
		std::atomic<int>  g_setupDropped{ 0 };
		shieldkin::setup::SaidBudget g_setupSaid;  // (r954) per load, SetupRules.h; under g_setupSaidLock (the VM's threads)
		std::mutex                   g_setupSaidLock;

		// (r978) one of kTraps is bound to the handle (its scripts are bound before its setup events are sent)
		bool OwnTrap(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle)
		{
			for (const char* name : shieldkin::setup::kTraps) {
				RE::BSTSmartPointer<RE::BSScript::Object> obj;
				if (a_vm->FindBoundObject(a_handle, name, obj) && obj) {
					return true;
				}
			}
			return false;
		}

		bool OwnSetupDropped(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_event)
		{
			if (!gates::Get().ownSetupScriptsStop || !g_setupServer.load() || !a_vm || !shieldkin::setup::IsSetupEvent(a_event.c_str())) {
				return false;
			}
			const auto* policy = a_vm->GetObjectHandlePolicy();
			const bool  ref = policy && (policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::Reference), a_handle) ||
                                          policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::ActorCharacter), a_handle));
			const auto  local = static_cast<RE::FormID>(a_handle & 0xFFFFFFFFull);
			shieldkin::setup::SetupEvent e{};
			e.gate = true;
			e.serverRuns = ServerRuns();
			e.serverSaid = true;
			e.reference = ref;
			e.serverForm = ref && (local >> 24) != 0xFF ? ToServer(local) : 0u;
			e.event = a_event.c_str();
			if (auto* r = ref ? RE::TESForm::LookupByID<RE::TESObjectREFR>(local) : nullptr) {
				const auto p = doors::ReadPuzzle(r);  // (r975)
				e.face = p && p->rotor;
				e.trap = gates::Get().ownTrapSetup && !e.face && r->GetFormType() == RE::FormType::Reference && OwnTrap(a_vm, a_handle);  // (r978)
			}
			if (!shieldkin::setup::DropOwnSetup(e)) {
				static std::atomic<int> kept{ 0 };
				if (e.trap && ++kept <= 200) {
					logger::info("quests: setup {} of {:08X}: a trap's own, run here (OwnTrapSetup, r978)", a_event.c_str(), e.serverForm);
				}
				return false;
			}
			const int n = ++g_setupDropped;
			const bool say = [] {
				std::scoped_lock l(g_setupSaidLock);
				return g_setupSaid.Say(Seconds());
			}();
			if (say) {
				logger::info("quests: setup {} of {:08X}: not run here, the server runs it (OwnSetupScriptsStop, r888; {} so far)", a_event.c_str(), e.serverForm, n);
			}
			return true;
		}

		// (r974, 12-23, [Experimental] OwnUseScriptsStop; docs/design/object-scripts.md section 6) a placed activator whose OnActivate the
		// server runs alone (`shieldkin.trig use`, server ownuse.rs): our press went to it as input, and our own engine's copy of the script
		// ran beside it from this game's state (Bleak Falls' lever: this game's own pillars, its own darts). Dropped, but for an activation
		// the server told (ToldActivation: a rotor's face shown by its script).
		sk::net::state::TrigHoldSet                g_useHold;  // (under g_trigLock)
		std::unordered_map<RE::FormID, double>     g_useTold;  // (under g_trigLock) local form -> when the told activation was made
		std::atomic<int>                           g_useDropped{ 0 };

		bool OwnUseDropped(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_event)
		{
			if (!gates::Get().ownUseScriptsStop || !a_vm || !shieldkin::setup::IsUseEvent(a_event.c_str())) {
				return false;
			}
			const auto* policy = a_vm->GetObjectHandlePolicy();
			const auto  local = static_cast<RE::FormID>(a_handle & 0xFFFFFFFFull);
			shieldkin::setup::UseEvent e{};
			e.gate = true;
			e.serverRuns = ServerRuns();
			// (r978) an actor's own too: a sleeping draugr's (masterAmbushScript), its wake the server's
			e.reference = policy && (local >> 24) != 0xFF && (policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::Reference), a_handle) ||
			                                                     policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::ActorCharacter), a_handle));
			e.event = a_event.c_str();
			if (!e.reference) {
				return false;
			}
			const auto form = ToServer(local);
			{
				std::scoped_lock l(g_trigLock);
				e.listed = g_useHold.Complete() && g_useHold.Has(form);
				if (const auto it = g_useTold.find(local); e.listed && it != g_useTold.end()) {
					e.told = Seconds() - it->second < shieldkin::setup::kToldFor;
					g_useTold.erase(it);
				}
			}
			if (!shieldkin::setup::DropOwnUse(e)) {
				return false;
			}
			const int n = ++g_useDropped;
			if (n <= 300) {
				logger::info("quests: use OnActivate of {:08X}: not run here, the server runs it (OwnUseScriptsStop, r974; {} so far)", form, n);
			}
			return true;
		}

		// (r975, 12-23, [Experimental] OwnEventScriptsStop; docs/design/object-scripts.md section 7) the deaths, fights, breaks, reads and unloads
		// the server runs alone for the references it names (`shieldkin.trig ev-<family>`, server ownevents.rs), dropped on our own copy.
		sk::net::state::TrigHoldSet g_eventHold[shieldkin::setup::kFamilyCount];  // (under g_trigLock)
		std::atomic<int>            g_eventDropped{ 0 };

		bool OwnEventDropped(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_event)
		{
			if (!gates::Get().ownEventScriptsStop || !a_vm) {
				return false;
			}
			const int family = shieldkin::setup::FamilyOf(a_event.c_str());
			if (family < 0) {
				return false;
			}
			const auto* policy = a_vm->GetObjectHandlePolicy();
			const auto  local = static_cast<RE::FormID>(a_handle & 0xFFFFFFFFull);
			shieldkin::setup::OwnEvent e{};
			e.gate = true;
			e.serverRuns = ServerRuns();
			e.reference = policy && (local >> 24) != 0xFF &&
			              (policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::Reference), a_handle) ||
							  policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::ActorCharacter), a_handle));
			e.event = a_event.c_str();
			if (!e.reference) {
				return false;
			}
			const auto form = ToServer(local);
			{
				std::scoped_lock l(g_trigLock);
				e.listed = g_eventHold[family].Complete() && g_eventHold[family].Has(form);
			}
			if (!shieldkin::setup::DropOwnEvent(e)) {
				return false;
			}
			const int n = ++g_eventDropped;
			if (n <= 300) {
				logger::info("quests: event {} of {:08X}: not run here, the server runs it (OwnEventScriptsStop, r975; {} so far)", a_event.c_str(), form, n);
			}
			return true;
		}

		// (r1082, 12-27, [Experimental] OwnGraphEventsStop; docs/design/object-scripts.md section 13) the placed things whose script sets a stage
		// from its own graph's event (`shieldkin.trig graph`, server ownevents.rs `graph_hold`): dropped on our own copy.
		sk::net::state::TrigHoldSet g_graphHold;  // (under g_trigLock)
		std::atomic<int>            g_graphDropped{ 0 };

		bool OwnGraphDropped(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_event)
		{
			if (!gates::Get().ownGraphEventsStop || !a_vm || !shieldkin::setup::IsGraphEvent(a_event.c_str())) {
				return false;
			}
			const auto* policy = a_vm->GetObjectHandlePolicy();
			const auto  local = static_cast<RE::FormID>(a_handle & 0xFFFFFFFFull);
			shieldkin::setup::GraphEvent e{};
			e.gate = true;
			e.serverRuns = ServerRuns();
			e.reference = policy && (local >> 24) != 0xFF &&
			              (policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::Reference), a_handle) ||
							  policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::ActorCharacter), a_handle));
			e.event = a_event.c_str();
			if (!e.reference) {
				return false;
			}
			const auto form = ToServer(local);
			{
				std::scoped_lock l(g_trigLock);
				e.listed = g_graphHold.Complete() && g_graphHold.Has(form);
			}
			if (!shieldkin::setup::DropOwnGraph(e)) {
				return false;
			}
			const int n = ++g_graphDropped;
			if (n <= 100) {
				logger::info("quests: graph event {} of {:08X}: not run here, the server runs it (OwnGraphEventsStop, r1082; {} so far)", a_event.c_str(), form, n);
			}
			return true;
		}

		// (r1063, 12-26, [Experimental] PhantomScriptServer; PhantomRules.h DropScript) no script of an MQ105 push trial phantom runs here: the
		// server's body carries the record's own script in this game too. SkyrimVM's sinks send OnMagicEffectApply (0x140962070) and OnHit
		// (0x140961C30) through this same vfunc (+0x130, 0x26) before the aliases' relay.
		std::atomic<int> g_phantomDropped{ 0 };

		bool OwnPhantomDropped(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_event)
		{
			const auto local = static_cast<RE::FormID>(a_handle & 0xFFFFFFFFull);
			if ((local >> 24) != 0xFF || !gates::Get().phantomScriptServer || !a_vm) {
				return false;  // (a phantom is made at run time, always)
			}
			const auto* policy = a_vm->GetObjectHandlePolicy();
			if (!policy || !policy->HandleIsType(static_cast<RE::VMTypeID>(RE::FormType::ActorCharacter), a_handle)) {
				return false;
			}
			auto* a = RE::TESForm::LookupByID<RE::Actor>(local);
			auto* base = a ? a->GetBaseObject() : nullptr;
			if (!base || base->GetFormID() != phantoms::kPhantomBase) {
				return false;
			}
			const phantoms::ScriptEvent e{ true, ServerRuns(), base->GetFormID(), spawns::CopyOf(a).net, spawns::ServerHoldsPhantoms(), a_event.c_str() };
			if (!phantoms::DropScript(e)) {
				return false;
			}
			const int n = ++g_phantomDropped;
			if (n <= 100) {
				logger::info("quests: phantom {:08X} ({:08X}) {}: its script not run here, the server runs it (PhantomScriptServer, r1063; {} so far)", local, e.netId,
					a_event.c_str(), n);
			}
			return true;
		}

		// (r1065, 12-26, [Experimental] StoryScriptsServer; StoryScriptRules.h) no engine event reaches a script of a quest the server runs, or of one of
		// its aliases. The engine's relay to the aliases (0x140967780, its functor 0x1409675E0) sends through this same vfunc (+0x130), with the
		// alias's own handle; a quest's own OnUpdate, OnAnimationEvent and OnGainLOS come with the quest's. Its own lock, never held over a call:
		// the engine sends events from inside calls made under the other locks here.
		std::mutex                                             g_storyQuestLock;
		std::set<std::uint32_t>                                g_storyQuests;       // (server numbering) the quests the server told a stage of
		std::set<std::pair<std::uint64_t, std::string>>        g_storyScriptSaid;   // (under g_storyQuestLock) a line once for each handle and event
		std::atomic<std::uint64_t>                             g_storyScriptDropped{ 0 };

		bool OwnStoryScriptDropped(RE::VMHandle a_handle, const RE::BSFixedString& a_event)
		{
			if (!gates::Get().storyScriptsServer || !ServerRuns()) {
				return false;
			}
			storyscripts::Event e{};
			e.gate = e.serverRuns = true;
			e.handle = storyscripts::Read(a_handle);
			e.quest = ToServer(e.handle.form);
			e.event = a_event.c_str();
			e.everyQuest = gates::Get().storyScriptsEveryQuest;
			e.mapped = LoadOrderMapped();
			e.isQuest = e.everyQuest && e.handle.kind == storyscripts::Kind::kForm && RE::TESForm::LookupByID<RE::TESQuest>(e.handle.form);
			{
				std::scoped_lock l(g_storyQuestLock);
				e.serverQuest = g_storyQuests.contains(e.quest);
			}
			const bool drop = storyscripts::Drop(e);
			if (!drop && !e.serverQuest && e.handle.kind != storyscripts::Kind::kAlias) {
				return false;  // (a reference's, an item's or an effect's own: the rules above)
			}
			const auto n = drop ? ++g_storyScriptDropped : g_storyScriptDropped.load();
			bool       say = false;
			{
				std::scoped_lock l(g_storyQuestLock);
				say = g_storyScriptSaid.size() < 1500 && g_storyScriptSaid.emplace(a_handle, a_event.c_str()).second;
			}
			if (say && drop) {
				logger::info("quests: story script {:08X}.{} {}: not run here, the server runs it (StoryScriptsServer, r1065; {} so far)", e.quest, e.handle.alias,
					a_event.c_str(), n);
			} else if (say) {
				const auto* own = storyscripts::OwnPlayers(e.quest, e.handle.alias, e.event);
				logger::info("quests: story script {:08X}.{} {}: run here ({})", e.quest, e.handle.alias, a_event.c_str(),
					own ? own->why : !e.quest || !e.mapped ? "a quest of this game's own mods, not in the server's load order" : "the server has told no stage of its quest");
			}
			return drop;
		}

		struct SendEventHook
		{
			static void thunk(RE::BSScript::IVirtualMachine* a_vm, RE::VMHandle a_handle, const RE::BSFixedString& a_event, RE::BSScript::IFunctionArguments* a_args)
			{
				if (OwnSetupDropped(a_vm, a_handle, a_event)) {
					return;  // (the cell-setup events carry no arguments: nothing of the caller's is kept or freed here)
				}
				if (OwnUseDropped(a_vm, a_handle, a_event)) {
					return;  // (r974; OnActivate's one argument stays the caller's, as when no script hears the event)
				}
				if (OwnEventDropped(a_vm, a_handle, a_event)) {
					return;  // (r975; the arguments stay the caller's, as OnActivate's)
				}
				if (OwnGraphDropped(a_vm, a_handle, a_event)) {
					return;  // (r1082; the arguments stay the caller's, as OnActivate's)
				}
				if (OwnPhantomDropped(a_vm, a_handle, a_event)) {
					return;  // (r1063; the arguments stay the caller's, as OnActivate's)
				}
				if (OwnStoryScriptDropped(a_handle, a_event)) {
					return;  // (r1065; the arguments stay the caller's: the relay sends the same ones to the next alias)
				}
				func(a_vm, a_handle, a_event, a_args);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
	}

	void Install()
	{
		REL::Relocation<std::uintptr_t> vtbl{ RE::BSScript::Internal::VirtualMachine::VTABLE[0] };
		DispatchHook::func = vtbl.write_vfunc(REL::Module::IsVR() ? 0x2A : 0x28, DispatchHook::thunk);
		logger::info("quests: VM dispatch hook installed");
		// (r888) the VM's SendEvent (IVirtualMachine 0x24; VR 0x26, two more slots before it): a placed reference's cell setup the server runs
		SendEventHook::func = vtbl.write_vfunc(REL::Module::IsVR() ? 0x26 : 0x24, SendEventHook::thunk);
		logger::info("quests: VM send-event hook installed (OwnSetupScriptsStop={})", gates::Get().ownSetupScriptsStop ? 1 : 0);
		if (auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton()) {
			vm->RegisterForLogEvent(&g_papyrusLog);
		} else {
			logger::warn("quests: no VM yet: the VM's errors won't be in this log");
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESActivateEvent>(&g_activateSink);
			{
				// (r747; ServerTriggers productionized by r760: always) ahead of the VM's own sinks: a crossing of a box the server runs alone is
				// stopped here (kStop), so its scripts never hear it
				src->PrependEventSink<RE::TESTriggerEnterEvent>(&g_trigSink);
				src->PrependEventSink<RE::TESTriggerLeaveEvent>(&g_trigSink);
				logger::info("quests: trigger sink installed ahead of the VM's (ServerTriggers, r747)");
			}
		}
	}

	void NoteServerStage(std::uint32_t a_quest)
	{
		NoteServerQuest(a_quest);  // (r1065)
		std::scoped_lock l(g_toldLock);
		g_told.insert(a_quest);  // (r1085)
	}

	void NoteServerQuest(std::uint32_t a_quest)
	{
		std::scoped_lock l(g_storyQuestLock);
		g_storyQuests.insert(a_quest);
	}

	void ForgetServerQuests()
	{
		std::scoped_lock l(g_storyQuestLock);
		g_storyQuests.clear();
		g_storyScriptSaid.clear();
	}

	void StageReported(std::uint32_t a_server, std::uint16_t a_stage)
	{
		std::scoped_lock l(g_shownLock);
		g_shownSaid[a_server] = a_stage;
	}

	bool UseIsServers(std::uint32_t a_server)
	{
		if (!gates::Get().ownUseScriptsStop || !ServerRuns()) {
			return false;
		}
		std::scoped_lock l(g_trigLock);
		return g_useHold.Complete() && g_useHold.Has(a_server);
	}

	void ToldActivation(RE::FormID a_local, bool a_on)
	{
		std::scoped_lock l(g_trigLock);
		if (a_on) {
			g_useTold[a_local] = Seconds();
		} else {
			g_useTold.erase(a_local);
		}
	}

	std::optional<bool> TwoStateOpenOf(RE::TESObjectREFR* a_ref) { return TwoStateOpen(a_ref); }

	bool TwoStateQuiet(RE::TESObjectREFR* a_ref, bool a_ownUse)
	{
		const auto read = TwoStateRead(a_ref);
		if (!read) {
			return false;
		}
		const auto form = a_ref ? ToServer(a_ref->GetFormID()) : 0u;
		std::scoped_lock l(g_lock);
		const auto       ap = g_setOpenAt.find(form);
		const bool       inFlight = ap != g_setOpenAt.end() && std::chrono::steady_clock::now() - ap->second.second < std::chrono::duration<double>(sk::net::state::kTwoStateSettle);
		return !sk::net::state::TwoStateReport(read->busy, a_ownUse, g_wanted.contains(form) || inFlight);
	}

	void WantTwoState(std::uint32_t a_serverForm, bool a_open)
	{
		NoteTwoFact(a_serverForm, a_open);
		std::scoped_lock l(g_lock);
		HoldTwo(a_serverForm, a_open);  // (r513: the server's latest, put on at load)
		const auto       it = g_wanted.find(a_serverForm);
		if (sk::net::state::TwoStateRearm(it == g_wanted.end() ? std::nullopt : std::optional<bool>(it->second.open), a_open)) {
			g_wanted[a_serverForm] = Wanted{ a_open, {} };
		}
	}

	// (mq-run round 307, ServerScenes) This game's engine copy of a server quest's scene that the server does not play is stopped (Scene.Stop
	// through the command path, as the server's own Scene.Stop commands run here), after kSceneGrace, at most every 3 s per scene: a save's
	// playing scene, one this game's own fragment started. A scene the server plays keeps playing here (its dialogue lines; its fragments
	// are dropped in the dispatch hook, its cast are the server's puppets). Main thread, twice a second; nothing kept but form ids.
	static void SceneGuard()
	{
		using clock = std::chrono::steady_clock;
		const auto now = clock::now();
		if (!gates::Get().serverScenes || !ServerRuns() || now - g_sceneGuardAt < std::chrono::milliseconds(500)) {
			return;
		}
		g_sceneGuardAt = now;
		bool                                                   heard = false;
		std::map<std::uint32_t, std::pair<std::uint32_t, int>> server;
		{
			std::scoped_lock sl(g_sceneLock);
			heard = g_sceneHeard;
			server = g_serverScenes;
		}
		if (!heard) {
			return;  // (an older server, or none heard yet: nothing is stopped)
		}
		if (!g_questScenesBuilt) {
			g_questScenesBuilt = true;
			if (auto* dh = RE::TESDataHandler::GetSingleton()) {
				for (auto* sc : dh->GetFormArray<RE::BGSScene>()) {
					if (sc && sc->parentQuest) {
						g_questScenes[sc->parentQuest->GetFormID()].push_back(sc->GetFormID());
					}
				}
			}
			logger::info("quests: ServerScenes: {} quests' scenes indexed", g_questScenes.size());
		}
		const auto ledger = story::AuthorityStages();
		for (const auto& [localQuest, scenes] : g_questScenes) {
			const auto quest = ToServer(localQuest);
			bool       servers = false;
			for (const auto id : scenes) {
				auto* sc = RE::TESForm::LookupByID<RE::BGSScene>(id);
				if (!sc || !sc->isPlaying) {
					g_scenePlayingSince.erase(id);
					continue;
				}
				if (!servers && !(servers = QuestServers(quest, ledger))) {
					break;  // (not a quest the server runs: its scenes are this game's)
				}
				const auto since = g_scenePlayingSince.try_emplace(id, now).first->second;
				const auto serverScene = ToServer(id);
				const auto                         listed = server.find(serverScene);
				const int                          serverPhase = listed != server.end() ? listed->second.second : 0;
				const shieldkin::puppet::GameScene gs{ true, true, true, true, listed != server.end(), std::chrono::duration<double>(now - since).count(), serverPhase };
				if (shieldkin::puppet::GameSceneStep(gs) != shieldkin::puppet::SceneStep::kStop) {
					continue;
				}
				if (const auto it = g_sceneStopAt.find(id); it != g_sceneStopAt.end() && now - it->second < std::chrono::seconds(3)) {
					continue;
				}
				g_sceneStopAt[id] = now;
				if (g_sceneStops++ < 100) {
					// (r479) a scene the server lists at phase -1 has not begun there (its start test waits): this copy ran ahead
					logger::info("quests: scene {:08X} of {:08X} plays here (phase {}) and {}: stopped (ServerScenes)", serverScene, quest,
						static_cast<int>(sc->currentPhaseIndex) - 1, listed != server.end() ? "waits to begin on the server (phase -1)" : "not on the server");
				}
				EngineCmd c;
				c.native = "Scene.Stop";
				c.target = serverScene;
				OnCommand(std::move(c));
			}
		}
	}

	namespace
	{
		// (round 316) the server's `shieldkin.story coming` lines, kept per NPC (written by the net thread, read by the eyes thread)
		std::mutex              g_comingLock;
		shieldkin::coming::Kept g_coming;
		double                  ComingClock() { return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count(); }
	}

	std::string ComingJson()
	{
		if (!gates::Get().comingFact) {
			return "[]";
		}
		std::scoped_lock l(g_comingLock);
		const double     now = ComingClock();
		g_coming.Expire(now);
		return g_coming.Json(now);
	}

	void OnWorldEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns == sk::net::state::kTrigNs && a_event.name == sk::net::state::kTrigHold) {
			// (r747) the trigger volumes the server runs alone: `<p|pn> <part>/<parts> <form> ..` (a fact, whole at every join; part 1 starts afresh)
			const auto       h = sk::net::state::ParseTrigHold(a_event.payload);
			std::scoped_lock l(g_trigLock);
			if (!h || !g_trigHold.Take(*h)) {
				logger::warn("quests: the server's trigger list: a part not taken ('{}')", a_event.payload.substr(0, 80));
				return;
			}
			if (g_trigHold.Complete()) {
				logger::info("quests: the server runs {} trigger volumes alone (bodies it tests: {}): this game's engine never fires its own copy of them for "
				             "those bodies (ServerTriggers, r747)",
					g_trigHold.Size(), h->npcs ? "the players and the placed NPCs" : "the players");
			}
			return;
		}
		if (a_event.ns == sk::net::state::kTrigNs && a_event.name == sk::net::state::kTrigWhole) {
			// (r955) the weapon racks' boxes: every body in them is the server's to judge (a fact, whole at every join, as `hold`)
			const auto       h = sk::net::state::ParseTrigHold(a_event.payload);
			std::scoped_lock l(g_trigLock);
			if (!h || !g_trigWhole.Take(*h)) {
				logger::warn("quests: the server's rack list: a part not taken ('{}')", a_event.payload.substr(0, 80));
			} else if (g_trigWhole.Complete()) {
				logger::info("quests: the server runs {} weapon racks' boxes for every body, an item too (OwnRackTriggersStop {}, r955)", g_trigWhole.Size(),
					gates::Get().ownRackTriggersStop);
			}
			return;
		}
		if (a_event.ns == sk::net::state::kTrigNs && a_event.name == "use") {
			// (r974) the activators whose OnActivate is the server's alone (a fact, whole at every join, as `hold`)
			const auto       h = sk::net::state::ParseTrigHold(a_event.payload);
			std::scoped_lock l(g_trigLock);
			if (!h || !g_useHold.Take(*h)) {
				logger::warn("quests: the server's activator list: a part not taken ('{}')", a_event.payload.substr(0, 80));
			} else if (g_useHold.Complete()) {
				logger::info("quests: the server runs {} activators' OnActivate alone (OwnUseScriptsStop {}, r974)", g_useHold.Size(), gates::Get().ownUseScriptsStop);
			}
			return;
		}
		if (a_event.ns == sk::net::state::kTrigNs && a_event.name == "graph") {
			// (r1082) the things whose own graph's events are the server's alone (a fact, whole at every join, as `use`)
			const auto       h = sk::net::state::ParseTrigHold(a_event.payload);
			std::scoped_lock l(g_trigLock);
			if (!h || !g_graphHold.Take(*h)) {
				logger::warn("quests: the server's graph event list: a part not taken ('{}')", a_event.payload.substr(0, 80));
			} else if (g_graphHold.Complete()) {
				logger::info("quests: the server runs {} things' own graph events alone (OwnGraphEventsStop {}, r1082)", g_graphHold.Size(), gates::Get().ownGraphEventsStop);
			}
			return;
		}
		if (const int family = a_event.ns == sk::net::state::kTrigNs ? shieldkin::setup::FamilyOfName(a_event.name) : -1; family >= 0) {
			// (r975) a family's references: a fact, whole at every join, as `use`
			const auto       h = sk::net::state::ParseTrigHold(a_event.payload);
			std::scoped_lock l(g_trigLock);
			auto&            set = g_eventHold[family];
			if (!h || !set.Take(*h)) {
				logger::warn("quests: the server's {} list: a part not taken ('{}')", a_event.name, a_event.payload.substr(0, 80));
			} else if (set.Complete()) {
				logger::info("quests: the server runs {} references' {} alone (OwnEventScriptsStop {}, r975)", set.Size(), a_event.name, gates::Get().ownEventScriptsStop);
			}
			return;
		}
		if (a_event.ns == "shieldkin.setup" && a_event.name == "runs") {
			// (r888) `1`: the server runs the placed references' cell setup for the party (main.rs, at each join and resume); `0` or absent: not
			const bool on = a_event.payload.starts_with("1");
			if (g_setupServer.exchange(on) != on) {
				logger::info("quests: the server {} the placed references' cell setup (OnLoad, OnCellAttach, OnCellLoad){}", on ? "runs" : "does not run",
					on && gates::Get().ownSetupScriptsStop ? ": this game's own copy is dropped (OwnSetupScriptsStop, r888)" : "");
			}
			return;
		}
		if (a_event.ns == "shieldkin.story" && a_event.name == "coming") {
			// (round 316) `<npc> <to> <eta> <space> <cell> <x> <y> <z> <waits> <seq>` or `<npc> 0`: a fact stream, latest wins per NPC
			if (gates::Get().comingFact) {
				std::scoped_lock l(g_comingLock);
				if (!g_coming.Take(a_event.payload, ComingClock())) {
					logger::info("quests: coming '{}' not taken (not a coming line, or older than the one kept)", a_event.payload);
				}
			}
			return;
		}
		if (a_event.ns == "shieldkin.scene" && a_event.name == "playing") {
			// (round 307) `<seq> [<SCENE>:<QUEST>:<phase> ...]`: the scenes the server plays (a fact stream, the whole set; latest seq wins, a
			// seq of 1 is a restarted server's first line). Kept whatever the gate (used in SceneGuard and the dispatch hook with ServerScenes).
			std::istringstream in(a_event.payload);
			std::uint32_t      seq = 0;
			if (!(in >> seq)) {
				unresolved::Payload("scene playing", a_event.payload);
				return;
			}
			std::map<std::uint32_t, std::pair<std::uint32_t, int>> set;
			std::string                                            tok;
			while (in >> tok) {
				const auto w = words::ParsePlaying(tok);
				if (!w) {
					unresolved::Payload("scene playing", tok);
					return;  // (malformed: dropped whole)
				}
				set[w->scene] = { w->quest, w->phase };
			}
			std::scoped_lock sl(g_sceneLock);
			if (g_sceneSeq && seq <= *g_sceneSeq && seq != 1) {
				return;  // (stale: a reordered older line)
			}
			if (!g_sceneHeard || set.size() != g_serverScenes.size()) {
				logger::info("quests: the server plays {} scene(s): {}", set.size(), a_event.payload);
			}
			g_sceneHeard = true;
			g_sceneSeq = seq;
			g_serverScenes = std::move(set);
			return;
		}
		if (a_event.ns != kWorldNs || a_event.name != "SetOpen") {
			return;
		}
		unsigned form = 0;
		int      open = 0;
		if (std::sscanf(a_event.payload.c_str(), "%x %d", &form, &open) != 2) {
			unresolved::Payload("world SetOpen", a_event.payload);
			return;
		}
		NoteTwoFact(form, open != 0);  // (round 372: the party's latest word, our own echo included)
		std::scoped_lock l(g_lock);
		HoldTwo(form, open != 0);  // (r513: the server relayed or put it back: its latest, our own accepted echo included)
		const auto       it = g_wanted.find(form);
		if (gates::Get().act2Settle && a_event.sender == net::MyId() && (it == g_wanted.end() || it->second.open == (open != 0))) {
			// (round 286) our own report's echo: what our engine shows or is moving to, acked; applying it is the flap (Bjorn, 2bfe5bbf)
			logger::info("quests: our own {:08X} {} came back: acked, not applied", form, open ? "open" : "shut");
			return;
		}
		logger::info("quests: #{}'s game says {:08X} is {}: set so here (once it's loaded)", a_event.sender, form, open ? "open" : "shut");
		if (sk::net::state::TwoStateRearm(it == g_wanted.end() ? std::nullopt : std::optional<bool>(it->second.open), open != 0)) {
			g_wanted[form] = Wanted{ open != 0, {} };  // (TellWorldStates: SetOpen while it differs, its 3D loaded)
		}
	}

	void OnLoadOrder(std::vector<std::string> a_plugins)
	{
		std::scoped_lock l(g_lock);
		g_serverPlugins = std::move(a_plugins);
		g_mapped = false;
	}

	RE::Actor* AliasHolder(std::uint32_t a_serverQuest, std::int32_t a_alias, bool& a_held)
	{
		const auto quest = ToLocal(a_serverQuest);
		a_held = gates::Get().storyFoesServer && std::ranges::any_of(g_holds, [&](const Hold& h) { return (h.quest == quest || h.quest == a_serverQuest) && h.alias == a_alias; });
		auto* ref = AliasRef(quest, a_alias);
		return ref ? ref->As<RE::Actor>() : nullptr;
	}

	std::uint32_t HeldAs(std::uint32_t a_serverQuest, std::int32_t a_alias)
	{
		const auto quest = ToLocal(a_serverQuest);
		const auto h = std::ranges::find_if(g_holds, [&](const Hold& x) { return (x.quest == quest || x.quest == a_serverQuest) && x.alias == a_alias; });
		return gates::Get().storyFoesServer && h != g_holds.end() ? h->netId : 0u;
	}

	std::uint32_t ToLocal(std::uint32_t a_serverForm) { return Map(g_toLocal, a_serverForm); }

	bool LoadOrderMapped() { return g_mapped; }

	std::uint32_t ToServer(std::uint32_t a_localForm) { return Map(g_toServer, a_localForm); }

	bool SeatMarkersSaid() { return g_seatMarkersSaid.load(); }

	bool HostSaysRan(std::uint32_t a_serverQuest)
	{
		return shieldkin::puppet::HostSaysRan(g_serverRuns, net::IsWorldHost(), g_hostPuppetSaid.load(),
			a_serverQuest && QuestServers(a_serverQuest, story::AuthorityStages()), gates::Get().noHostWords);
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h: after OnNewSession; g_serverSet and g_serverStarted stand: a quest running here because a server started it is not this game's own start)
	{
		std::size_t n = 0;
		{
			std::scoped_lock l(g_lock);
			n += g_cmds.size() + g_stages.size() + g_wanted.size();
			g_cmds.clear(), g_stages.clear(), g_applying.clear(), g_wanted.clear(), g_setOpenAt.clear();
			g_chosen.clear();  // (a choice's fragment may run here only by this server's word)
			g_newRun.Set();
		}
		{
			std::scoped_lock l(g_twoFactLock);
			n += g_twoFact.size();
			g_twoFact.clear();
		}
		{
			std::scoped_lock l(g_toldLock);
			g_told.clear();
		}
		{
			std::scoped_lock l(g_comingLock);
			g_coming = {};
		}
		std::scoped_lock l(g_sceneLock);
		n += g_serverScenes.size();
		g_serverScenes.clear();
		g_sceneSeq.reset();  // (its lines are numbered from 1 again; one heard first at 2 was dropped until it passed the last run's)
		return n;
	}

	void OnNewSession()
	{
		if (!gates::Get().newServerNewWorld) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (!g_holds.empty()) {
			logger::info("quests: a new session: {} alias hold(s) of the server before are over (NewServerNewWorld)", g_holds.size());
		}
		// this server tells its own at the join: a hold of the last one named a number that is nobody's now, and kept this game's copy away for it
		g_holds.clear();
		for (const auto q : g_eventQuests) {
			g_serverStarted.erase(q);
		}
		g_eventQuests.clear();
		std::erase_if(g_cmds, [](const EngineCmd& c) { return EqualsI(c.native, "ShieldKin.ServerHolds") || EqualsI(c.native, "ShieldKin.EventQuest"); });
	}

	void OnWelcome(bool a_serverRunsQuests)
	{
		g_serverRuns = a_serverRunsQuests;
		g_hostPuppetSaid = false;  // (until this server's caps say so)
		g_worldStrictSaid = false;
		g_seatMarkersSaid = false;
		{
			std::scoped_lock l(g_shownLock);
			g_shownSaid.clear();  // (r1063: this server has heard none of it)
		}
		{
			std::scoped_lock l(g_lock);
			g_twoHeld.clear();  // (r513: this server's facts come again)
		}
		{
			std::scoped_lock l(g_trigLock);
			g_trigWhole.Clear();
			g_useHold.Clear();  // (r974)
			g_graphHold.Clear();  // (r1082)
			for (auto& s : g_eventHold) {
				s.Clear();  // (r975)
			}
			g_trigHold.Clear();  // (r747: this server's list comes in its join replay; until then every box is the engine's)
		}
		g_setupServer = false;  // (r888: this server says again at the join whether it runs the cell setup; until then each game runs its own)
		logger::info("quests: {}", a_serverRunsQuests ? "the server runs the quests (stage fragments run there, not here)" : "this game runs its own quests");
	}

	void OnCaps(std::string_view a_caps)
	{
		const bool said = shieldkin::puppet::CapsSay(a_caps, shieldkin::puppet::kHostPuppetCap);
		// ([Experimental] HostPuppet productionized by r760: the answer is the server's word alone; `qf 0`, the gate off, is gone)
		// (r497) the answer goes out at the instant the drop flips (server hostpuppet.rs: one ordered channel; a stage report sent
		// before it is judged as the engine's)
		if (const auto answer = shieldkin::puppet::HostPuppetAnswer(said); !answer.empty()) {
			net::SendReliable(sk::net::Encode(sk::net::ModEvent{ net::MyId(), sk::net::kBroadcast, std::string(shieldkin::puppet::kHostPuppetNs),
				std::string(shieldkin::puppet::kHostPuppetWord), std::string(answer) }));
			logger::info("quests: host puppet: answered the caps: {}", answer);
		}
		g_hostPuppetSaid = said;
		g_worldStrictSaid = shieldkin::puppet::CapsSay(a_caps, shieldkin::puppet::kWorldStrictCap);
		g_seatMarkersSaid = shieldkin::puppet::CapsSay(a_caps, shieldkin::puppet::kSeatMarkersCap);  // (r1032)
		logger::info("quests: the server {} (r513)", g_worldStrictSaid.load() ?
			"is strict (world_strict): no causer-less two-state report is sent, a granted lever's children follow its act2 facts" :
			"does not say world_strict: causer-less two-state reports are sent as before");
		logger::info("quests: host puppet: built in (r760), the server {} -> as the world host this game {}",
			said ? "sends the host every story command (host_puppet)" : "does not say host_puppet",
			shieldkin::puppet::HostPuppetMode(said) ? "drops the stage fragments of the server's quests (a puppet, like a guest)" : "runs quest stage fragments itself (as before)");
	}

	void OnCommand(EngineCmd a_cmd)
	{
		if (gates::Get().serverStartKept && a_cmd.target && EqualsI(a_cmd.native, "ShieldKin.EventQuest")) {
			NoteServerQuest(a_cmd.target);  // (r1088) its scripts are the server's from its start, not from its first stage
		}
		std::scoped_lock l(g_lock);
		if (a_cmd.target && (EqualsI(a_cmd.native, "Quest.Start") || EqualsI(a_cmd.native, "Quest.SetStage") || EqualsI(a_cmd.native, "Quest.SetCurrentStageID") ||
								  EqualsI(a_cmd.native, "ShieldKin.EventQuest"))) {
			const bool event = EqualsI(a_cmd.native, "ShieldKin.EventQuest");  // (r1024)
			if (event && !g_serverStarted.contains(a_cmd.target)) {
				g_eventQuests.insert(a_cmd.target);
			}
			if (g_serverStarted.insert(a_cmd.target).second && (event || EqualsI(a_cmd.native, "Quest.Start"))) {
				// (the own-quest-start probe's line)
				logger::info("story: the server starts quest {:08X} here ({})", a_cmd.target, event ? "a story event's: it runs on the server, no Quest.Start" : "Quest.Start");
			}
		}
		g_cmds.push_back(std::move(a_cmd));
	}

	void OnDecisions(sk::net::Decisions a_decisions)
	{
		std::scoped_lock l(g_lock);
		g_decisionFragments.clear();
		for (auto& f : a_decisions.fragments) {
			g_decisionFragments[{ f.quest, f.function }] = f.stage;
		}
		logger::info("quests: {} story-choice fragments wait for party votes", g_decisionFragments.size());
	}

	void OnServerStage(std::uint32_t a_quest, std::uint16_t a_stage)
	{
		if (!ServerRuns()) {
			return;
		}
		NoteServerQuest(a_quest);  // (r1065)
		std::scoped_lock l(g_lock);
		g_chosen.insert({ a_quest, a_stage });  // a story choice the server set: its fragment may run now
		g_stages.emplace_back(a_quest, a_stage);
		g_serverSet.insert(a_quest);
	}

	bool ServerSetStageOf(std::uint32_t a_serverQuest)
	{
		std::scoped_lock l(g_lock);
		return g_serverSet.contains(a_serverQuest);
	}

	bool ServerStarted(std::uint32_t a_serverQuest)
	{
		if (story::AuthorityStages().contains(a_serverQuest)) {
			return true;
		}
		std::scoped_lock l(g_lock);
		return g_serverSet.contains(a_serverQuest) || g_serverStarted.contains(a_serverQuest);
	}

	bool ServerRuns() { return g_serverRuns && g_inGame; }

	std::optional<std::uint16_t> StageBehind(RE::FormID a_localQuest)
	{
		const auto q = ToServer(a_localQuest);
		auto*      quest = RE::TESForm::LookupByID<RE::TESQuest>(a_localQuest);
		if (!q || !quest || !ServerRuns() || !Runs(quest)) {
			return std::nullopt;  // (not the server's, or not running here: StageConform leaves it too, so a hold can't help)
		}
		std::optional<std::uint16_t> want;  // the newest of: a stage still queued here, else the ledger's
		{
			std::scoped_lock l(g_lock);
			for (const auto& [sq, st] : g_stages) {
				if (sq == q) {
					want = st;
				}
			}
		}
		if (!want) {
			for (const auto& [sq, st] : g_stageQueue) {
				if (sq == q) {
					want = st;
				}
			}
		}
		if (!want) {
			const auto ledger = story::AuthorityStages();
			if (const auto it = ledger.find(q); it != ledger.end()) {
				want = it->second;
			}
		}
		if (!want || quest->GetCurrentStageID() == *want) {
			g_hurry.erase(q);
			return std::nullopt;
		}
		g_hurry[q] = std::chrono::steady_clock::now();
		return want;
	}

	bool ServerSaidSo() { return g_serverRuns; }

	void OnGameStarted()
	{
		if (gates::Get().scanRebaseline) {
			g_twoSeen.clear();  // (mq-run round 286: the save's state is a baseline, never a change against the last session's scan)
		}
		if (gates::Get().worldEffectsAfterLoad && !g_effectsApplied.empty()) {
			// (r837, 12-18, [Experimental] WorldEffectsAfterLoad) a load rebuilt the world's 3D: every effect goes on again when its
			// reference's 3D is here (ApplyWorldEffects), as the comment there promises ("once per load of the reference's 3D"). The
			// frame never ran while the 3D was unloaded (the loading screen), so ApplyWorldEffects' own unload check missed it.
			logger::info("quests: a game loaded: {} world effect(s) go on again when their references' 3D is here (WorldEffectsAfterLoad)", g_effectsApplied.size());
			g_effectsApplied.clear();
		}
		if (g_inGame.exchange(true)) {
			return;
		}
		logger::info("quests: game started{}", g_serverRuns ? "; the server runs its quests" : "");
	}

	void OnMainMenu()
	{
		g_inGame = false;
		g_caughtUp = false;  // (the next load may be from before the server's story)
	}

	bool Applying(std::uint32_t a_quest, std::uint16_t a_stage)
	{
		std::scoped_lock l(g_lock);
		return g_applying.contains({ a_quest, a_stage });
	}

	namespace
	{
		// (CommandBudget) one command through Run with its callback tracked in a lane. True: the VM took a call for it (it is in flight).
		bool RunTracked(const EngineCmd& a_c, shieldkin::cmdq::Lane& a_lane, std::uint64_t a_key, bool a_slow, bool a_own = false)
		{
			const auto id = ++g_flightId;
			a_lane.Sent(id, a_key, a_slow, Seconds(), a_own);  // before the call: its callback only leaves the id, read next frame
			g_trackId = id;
			g_trackSent = false;
			g_effectOf.clear();
			g_trackHeld = 0;
			Run(a_c);
			g_trackId = 0;
			const auto heldFor = std::exchange(g_trackHeld, 0);
			if (!g_trackSent) {
				npcs::WordDone(heldFor);
				a_lane.Finished(id);  // applied in place, held or failed: nothing to wait for
				if (!g_effectOf.empty()) {
					logger::info("quests: after {}: {}", g_effectOf, ControlsState());
					g_effectOf.clear();
				}
				return false;
			}
			g_flightInfo[id] = FlightInfo{ g_running, g_effectOf, heldFor };
			g_effectOf.clear();
			return true;
		}

		// (CommandBudget) the drain: callbacks in, the watchdog, the player locks at once, then the world queue by CommandBudget.h's rule.
		// Bounded a frame: kBudget (32) world calls and one lock call per thing to the VM; 512 commands looked at.
		void DrainBudgeted(double a_now)
		{
			namespace q = shieldkin::cmdq;
			std::vector<std::uint64_t> fin;
			{
				std::scoped_lock l(g_finLock);
				fin.swap(g_fin);
			}
			for (const auto id : fin) {
				if (!g_lane.Finished(id) && !g_lockLane.Finished(id)) {
					if (const auto late = g_overdue.find(id); late != g_overdue.end()) {
						logger::info("quests: {} ended after all, {:.1f} s after it was sent", late->second.first, a_now - late->second.second);
						g_overdue.erase(late);
					}
				}
				if (const auto it = g_flightInfo.find(id); it != g_flightInfo.end()) {
					if (!it->second.effect.empty()) {
						logger::info("quests: after {}: {}", it->second.effect, ControlsState());
					}
					npcs::WordDone(it->second.heldFor);
					g_flightInfo.erase(it);
				}
			}
			for (auto* lane : { &g_lane, &g_lockLane }) {
				for (const auto& f : lane->Expire(a_now)) {
					const auto        it = g_flightInfo.find(f.id);
					const std::string text = it != g_flightInfo.end() ? it->second.text : std::string("?");
					if (f.own) {  // (r985) its own thing's alone: nobody else waited for it
						logger::info("quests: a call on one thing has not ended in 5 s: {} (sent {:.1f} s ago); that thing's next goes on, nothing else waited", text,
							a_now - f.since);
					} else {
						logger::warn("quests: a command didn't finish in 5 s: {} (dispatched {:.1f} s ago, {} queued behind it); going on", text, a_now - f.since,
							g_pending.size());
						watchdog::Story("(didn't finish in 5 s: " + text + ")");
					}
					if (g_overdue.size() < 64) {
						g_overdue[f.id] = { text, f.since };
					}
					if (it != g_flightInfo.end()) {
						npcs::WordDone(it->second.heldFor);
						g_flightInfo.erase(it);
					}
				}
			}
			for (auto& item : g_locks.Take(g_lockLane)) {
				RunTracked(item.cmd, g_lockLane, static_cast<std::uint64_t>(item.key), false);
			}
			std::size_t sent = 0, at = 0;
			const bool  perRef = gates::Get().commandPerRef;  // (r985)
			q::Frame    frame;
			for (std::size_t looked = 0; looked < 512 && !g_busy && at < g_pending.size(); ++looked) {
				const auto& f = g_pending[at];
				const bool  fade = !f.args.empty() && f.args[0].kind == CmdArg::Kind::kBool && f.args[0].i != 0;
				const auto  kind = q::WithScriptOpen(perRef && gates::Get().scriptOpenLatent, q::Classify(f.native, f.target, fade), f.native);  // (r1095)
				const bool  own = perRef && q::Own(kind, f.target);
				bool        hold = false;
				if (perRef) {
					std::vector<std::uint32_t> named;
					for (const auto& a : f.args) {
						if (a.kind == CmdArg::Kind::kForm && a.form) {
							named.push_back(a.form);
						}
					}
					const auto go = frame.Next(g_lane, kind, f.target, named, sent);
					if (go == q::Frame::Do::kStop) {
						break;
					}
					if (go == q::Frame::Do::kSkip) {
						++at;
						continue;
					}
					hold = go == q::Frame::Do::kSendHold;
				} else {
					const auto go = g_lane.Decide(kind, f.target, sent, true);
					if (go == q::Go::kStop) {
						break;
					}
					hold = go == q::Go::kWait;
				}
				auto c = std::move(g_pending[at]);
				g_pending.erase(g_pending.begin() + static_cast<std::ptrdiff_t>(at));
				if (gates::Get().storyEnableStale && c.target && !servermade::Made(c.target) && q::EnableWord(c.native) == true) {  // (r1095; CommandBudget.h StaleEnable)
					auto*      ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(c.target);
					const bool thing = ref && !ref->Is(RE::FormType::ActorCharacter);
					if (thing && q::StaleEnable(true, c.native, thing, statepipe::ToldEnable(ToServer(c.target)))) {
						logger::info("quests: {} on {:08X} not sent: the server has told it off since (StoryEnableStale)", c.native, ToServer(c.target));
						continue;
					}
				}
				if (ShutsOurWay(c)) {
					logger::info("quests: {} on {:08X} would shut a way in by our player: held until we're through", c.native, c.target);
					g_held.push_back({ std::move(c) });
					continue;
				}
				if (const auto where = Ahead(c)) {
					logger::info("quests: {} on {:08X} changes the world where the party is, at ({:.0f},{:.0f},{:.0f}), {:.0f} from us: held until we get there",
						c.native, c.target, where->x, where->y, where->z, RE::PlayerCharacter::GetSingleton()->GetPosition().GetDistance(*where));
					g_held.push_back({ std::move(c), where, RE::PlayerCharacter::GetSingleton()->GetParentCell()->GetFormID() });
					continue;
				}
				if (RunTracked(c, g_lane, c.target, hold || own, own)) {
					++sent;
				}
			}
		}
	}

	void Update()
	{
		// Still at the main menu (the party's game began without us): the server's commands wait for our own
		// New Game. Run there, they would start the story in the menu's world and skip character creation.
		if (!g_inGame) {
			return;
		}
		std::deque<EngineCmd>                                cmds;
		std::deque<std::pair<std::uint32_t, std::uint16_t>> stages;
		{
			std::scoped_lock l(g_lock);
			if (g_newRun.Take()) {  // (r1097) the last server's orders not carried out yet are not this one's: it says its own at the join
				newrun::Dropped("quests", g_pending.size() + g_held.size() + g_absent.Size() + g_stageQueue.size() + g_starting.size() + g_wantObjectives.size() + g_locks.Size());
				g_pending.clear(), g_held.clear(), g_absent.Clear(), g_stageQueue.clear(), g_starting.clear(), g_wantObjectives.clear();
				g_locks = {};
				g_conform.clear(), g_hurry.clear(), g_followed.clear(), g_stageSetAt.clear();
			}
			cmds.swap(g_cmds);
			stages.swap(g_stages);
			const auto now = std::chrono::steady_clock::now();
			std::erase_if(g_applying, [&](const auto& a) { return now - a.second > std::chrono::seconds(10); });
			for (auto& s : stages) {
				g_applying[s] = now;
			}
		}
		BuildMap();
		SceneGuard();
		g_stageQueue.insert(g_stageQueue.end(), stages.begin(), stages.end());
		stages.clear();
		const auto now = std::chrono::steady_clock::now();
		if (!shieldkin::puppet::StagesOneAtATime(net::IsWorldHost(), g_hostPuppetSaid.load())) {
			stages.swap(g_stageQueue);
		} else {
			std::set<std::uint32_t> later;  // quests with a stage still waiting: their later stages wait behind it
			for (auto it = g_stageQueue.begin(); it != g_stageQueue.end();) {
				const auto q = it->first;
				auto*      quest = RE::TESForm::LookupByID<RE::TESQuest>(ToLocal(q));
				if (later.contains(q)) {
					++it;
					continue;
				}
				if (quest && StageDone(quest, it->second) && quest->GetCurrentStageID() >= it->second) {
					logger::info("quests: {:08X} {} already done here (our own fragments set it)", q, it->second);
					it = g_stageQueue.erase(it);
					continue;
				}
				if (const auto at = g_stageSetAt.find(q); at != g_stageSetAt.end() && now - at->second < kStageGap) {
					later.insert(q);
					++it;
					continue;
				}
				stages.push_back(*it);
				g_stageSetAt[q] = now;
				later.insert(q);
				{
					std::scoped_lock l(g_lock);
					g_applying[*it] = now;  // (from when it's set, not when it came)
				}
				it = g_stageQueue.erase(it);
			}
		}
		for (auto [q, s] : stages) {
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(ToLocal(q));
			if (!quest) {
				unresolved::Record("quest stage", q);
			}
			if (!quest || quest->GetCurrentStageID() == s) {
				continue;
			}
			if (!Runs(quest)) {
				auto& st = g_starting[quest->GetFormID()];
				st.quest = q, st.stage = s;
				if (st.tries == 0) {
					st.next = std::chrono::steady_clock::now() + std::chrono::seconds(3);
				}
			}
			// (mq-run round 301, TalkStageFirst) a server stage that this game's own engine ran ahead of the server (a scene fragment; the
			// mirror put the quest back to the ledger's stage then): SetStage would be refused as run, and the quest would sit a stage behind
			// until StageConform's hold (1.5 s + 2 s), so a greeting that reads the stage finds no line. Made the current stage at once, as
			// StageConform's mark does: no fragment, no journal entry, nothing re-run.
			if (gates::Get().talkStageFirst && gates::Get().stageConform && Runs(quest) && StageDone(quest, s) && quest->GetCurrentStageID() < s) {
				logger::info("quests: {:08X} '{}' server stage {} ran here already (this game's own engine ran it ahead of the server): current stage set "
				             "to {} at once (was {}), nothing re-run",
					q, quest->GetName(), s, s, quest->GetCurrentStageID());
				watchdog::Story(std::format("server stage {:08X} {} marked here at once (ran here already)", quest->GetFormID(), s));
				quest->currentStage = s;
				++g_marked;
				continue;
			}
			// The stage and journal here; its fragments are dropped by the hook (they ran on the server).
			watchdog::Story(std::format("server stage {:08X} {} set here", quest->GetFormID(), s));
			SetStage(quest->GetFormID(), s);
		}
		RetryStarts();
		KeepHolds();
		KeepPhantoms();
		ConformToLedger();
		SyncObjectives();
		for (auto it = g_held.begin(); it != g_held.end();) {
			auto*      player = RE::PlayerCharacter::GetSingleton();
			const bool waiting = it->at ? (player && player->GetParentCell() && player->GetParentCell()->GetFormID() == it->cell &&
			                                  player->GetPosition().GetDistance(*it->at) > 700.0f)
			                            : ShutsOurWay(it->c);
			if (waiting) {
				++it;
				continue;
			}
			logger::info("quests: held {} on {:08X} applied ({})", it->c.native, it->c.target, it->at ? "we're where the party was" : "we're through");
			g_pending.push_back(std::move(it->c));
			it = g_held.erase(it);
		}
		if (g_absent.Size()) {  // (HoldOrders) commands whose target has appeared: run in order with the rest
			g_absent.Drain(1.0, Seconds(), 16, [](std::uint64_t, EngineCmd& a_c) {
				if (!HereToRun(a_c.target)) {
					return sk::net::delivery::Try::kWait;
				}
				logger::info("quests: held {} on {:08X}: it's here now: run", a_c.native, a_c.target);
				g_pending.push_back(std::move(a_c));
				return sk::net::delivery::Try::kApplied;
			});
		}
		for (auto& c : cmds) {
			// The server's form ids in this game's numbering; a command about something this game doesn't
			// have (another runtime's own plugin) is skipped.
			const auto target = ToLocal(c.target);
			if (c.target && !target) {
				++g_notHere;
				unresolved::Note("engine command", c.target, unresolved::Kind::kCannot, std::format("its plugin is not in this game ({})", c.native));
				continue;
			}
			c.target = target;
			if (const int key = gates::Get().commandBudget ? shieldkin::cmdq::LockKey(c.native, c.target) : 0) {
				// (CommandBudget) a player lock: a fact, not behind the world's commands; an older unsent one of the same switch is replaced
				for (auto& a : c.args) {
					if (a.kind == CmdArg::Kind::kForm) {
						a.form = ToLocal(a.form);
					}
				}
				const std::string native = c.native;
				if (const auto dropped = g_locks.Put(key, std::move(c))) {
					logger::info("quests: {} replaces {} older one(s) of its kind not sent yet", native, dropped);
				}
				continue;
			}
			if (show::HoldsAbsent(gates::Get().holdOrders, gates::Get().holdEnables, Family(c.native))) {
				g_absent.Erase(AbsentKey(c));  // a newer command about the same state replaces a held one (never applied out of order)
			}
			for (auto& a : c.args) {
				if (a.kind == CmdArg::Kind::kForm) {
					a.form = ToLocal(a.form);
				}
			}
			// (a later enable/disable of a held one's ref supersedes it: never applied out of order)
			std::erase_if(g_held, [&](const Held& held) { const auto& h = held.c; return h.target == c.target && h.native.starts_with("ObjectReference.") &&
			                                                       c.native.starts_with("ObjectReference.") &&
			                                                       (c.native.find("able") != std::string::npos); });
			g_pending.push_back(std::move(c));
		}
		if (gates::Get().commandBudget && gates::Get().enableLastWins && !cmds.empty()) {
			// (r1047, EnableLastWins; the rule: CommandBudget.h) the story switched a thing on and off again before we sent the Enable: only the Disable
			const auto dropped = shieldkin::cmdq::DropSuperseded(g_pending, [](const EngineCmd& a_c) {
				shieldkin::cmdq::Look look{ a_c.native, a_c.target, !a_c.args.empty() && a_c.args[0].kind == CmdArg::Kind::kBool && a_c.args[0].i != 0 };
				// (the queue holds this game's own ids: ToLocal was done as each command came, and must not be done twice. A server-made id, FD or FE,
				// passes ToLocal as it is and is no form here; the spawns hold only characters by those, so it is never a thing)
				if (a_c.target && !servermade::Made(a_c.target)) {
					auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_c.target);
					look.thing = ref && !ref->Is(RE::FormType::ActorCharacter);  // (nothing here by that id: unknown, nothing dropped)
				}
				for (const auto& a : a_c.args) {
					if (a.kind == CmdArg::Kind::kForm && a.form) {
						look.args.push_back(a.form);
					}
				}
				return look;
			});
			if (dropped) {
				logger::info("quests: {} Enable call(s) not sent: a later Disable of the same thing was queued already (EnableLastWins)", dropped);
			}
		}
		if (g_busy && std::chrono::steady_clock::now() - g_busySince > std::chrono::seconds(5)) {
			logger::warn("quests: a command didn't finish in 5 s: {} (dispatched {:.1f} s ago, {} queued behind it); going on", g_running,
				std::chrono::duration<double>(std::chrono::steady_clock::now() - g_busySince).count(), g_pending.size());
			watchdog::Story("(didn't finish in 5 s: " + g_running + ")");
			g_busy = false;
		}
		const double nowS = Seconds();
		if (g_backlog.Note(g_pending.size() + g_locks.Size(), false, nowS) == shieldkin::cmdq::Backlog::Say::kOver) {
			logger::info("quests: command backlog: {} queued (over {}){}", g_pending.size() + g_locks.Size(), shieldkin::cmdq::kBacklogLog,
				gates::Get().commandBudget ? std::format("; up to {} a frame", shieldkin::cmdq::kBudget) : std::string("; one at a time (CommandBudget off)"));
		}
		if (gates::Get().commandBudget) {
			DrainBudgeted(nowS);
		}
		while (!gates::Get().commandBudget && !g_busy && !g_pending.empty()) {
			if (!g_effectOf.empty()) {  // (the one before finished)
				logger::info("quests: after {}: {}", g_effectOf, ControlsState());
				g_effectOf.clear();
			}
			auto c = std::move(g_pending.front());
			g_pending.pop_front();
			if (ShutsOurWay(c)) {
				logger::info("quests: {} on {:08X} would shut a way in by our player: held until we're through", c.native, c.target);
				g_held.push_back({ std::move(c) });
				continue;
			}
			if (const auto at = Ahead(c)) {
				logger::info("quests: {} on {:08X} changes the world where the party is, at ({:.0f},{:.0f},{:.0f}), {:.0f} from us: held until we get there",
					c.native, c.target, at->x, at->y, at->z, RE::PlayerCharacter::GetSingleton()->GetPosition().GetDistance(*at));
				g_held.push_back({ std::move(c), at, RE::PlayerCharacter::GetSingleton()->GetParentCell()->GetFormID() });
				continue;
			}
			Run(c);
		}
		if (!g_busy && !g_effectOf.empty()) {
			logger::info("quests: after {}: {}", g_effectOf, ControlsState());
			g_effectOf.clear();
		}
		if (g_backlog.Note(g_pending.size() + g_locks.Size(), !g_busy && g_lane.Idle() && g_lockLane.Idle(), Seconds()) == shieldkin::cmdq::Backlog::Say::kDrained) {
			logger::info("quests: command backlog drained in {:.1f} s (peak {} queued)", Seconds() - g_backlog.since, g_backlog.peak);
		}
		if (!g_caughtUp && g_mapped && ServerRuns()) {
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* ui = RE::UI::GetSingleton();
			const bool inWorld = player && player->Is3DLoaded() && ui && !ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) && !ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
			const auto t = std::chrono::steady_clock::now();
			if (!inWorld) {
				g_inWorldSince = {};
			} else if (g_inWorldSince == std::chrono::steady_clock::time_point{}) {
				g_inWorldSince = t;
			} else if (t - g_inWorldSince > std::chrono::seconds(5)) {
				g_caughtUp = true;
				std::size_t n = 0;
				std::string which;
				for (auto [q, st] : story::AuthorityStages()) {
					auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(ToLocal(q));
					if (!quest || StageDone(quest, st) || quest->GetCurrentStageID() == st) {
						continue;
					}
					{
						std::scoped_lock l(g_lock);
						g_stages.emplace_back(q, st);
						g_serverSet.insert(q);
					}
					if (n++ < 12) {
						which += std::format("{}{:08X} {} (here {})", which.empty() ? "" : ", ", q, st, quest->GetCurrentStageID());
					}
				}
				logger::info("quests: caught up with the server's story: {} stage(s) this game hadn't run{}{}", n, n ? ": " : "", which);
			}
		}
		static auto nextNote = std::chrono::steady_clock::time_point{};
		if (std::chrono::steady_clock::now() >= nextNote) {
			nextNote = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
			std::string queued;
			for (std::size_t k = 0; k < g_pending.size() && k < 8; ++k) {
				queued += std::format("{}{} on {:08X}", k ? "; " : "", g_pending[k].native, g_pending[k].target);
			}
			watchdog::Note("quests", std::format("{}; {} queued [{}], {} held, {} stages to set; last run: {}",
				g_busy ? std::format("BUSY for {:.1f} s", std::chrono::duration<double>(std::chrono::steady_clock::now() - g_busySince).count())
					   : g_lane.Idle() && g_lockLane.Idle() ? std::string("idle") : std::format("{} + {} lock call(s) in flight", g_lane.InFlight(), g_lockLane.InFlight()),
				g_pending.size() + g_locks.Size(), queued, g_held.size(), g_stageQueue.size(), g_running.empty() ? "none" : g_running));
		}
		TellWorldStates();
		ScanTwoStates();
		HoldInnWalls();
		KeepOurWayIn();
		HoldSeat();
		ApplyNudge();
		WatchPlayerKnock();
		ApplyWorldEffects();
		ApplySides();
	}

	std::string Summary()
	{
		std::scoped_lock l(g_lock);
		std::string failed;
		for (auto& [n, k] : g_failedBy) {
			failed += std::format("{} x{}, ", n, k);
		}
		const auto& ab = g_absent.Stats();
		return std::format("server runs quests: {}; {} commands run, {} about things not in this game, {} failed ({}); {} script variables not here; {} server stages applied; {} local fragments not run{}; "
		                   "held for an absent target {} ({} now, {} ran later, {} expired); following the ledger: {} stages marked, {} set again",
			g_serverRuns.load(), g_run, g_notHere, g_failed, failed.empty() ? "none" : failed, g_varsSkipped, g_applied, g_dropped, g_seat ? std::format("; seated on {:08X}", g_seat->vehicle) : "",
			g_absentHeld, g_absent.Size(), ab.applied, ab.expired, g_marked, g_conformSet);
	}

	bool MovementEnabled()
	{
		auto* map = RE::ControlMap::GetSingleton();
		return map && map->IsMovementControlsEnabled();
	}

	std::string ControlsState()
	{
		auto*       map = RE::ControlMap::GetSingleton();
		auto*       player = RE::PlayerCharacter::GetSingleton();
		std::string out;
		if (map) {
			std::uint32_t enabled = 0, stored = 0;
			map->GetControlsState(enabled, stored);
			out = std::format("controls {:08X} (stored {:08X}): move={} look={} fight={} activate={} jump={} sneak={} menu={} pov={}", enabled, stored,
				map->IsMovementControlsEnabled(), map->IsLookingControlsEnabled(), map->IsFightingControlsEnabled(), map->IsActivateControlsEnabled(),
				map->IsJumpingControlsEnabled(), map->IsSneakingControlsEnabled(), map->IsMenuControlsEnabled(), map->IsPOVSwitchControlsEnabled());
		}
		if (player) {
			const auto* st = player->AsActorState();
			auto*       pkg = player->GetCurrentPackage();
			auto        furniture = player->GetOccupiedFurniture().get();
			out += std::format("; life={} sit={} knock={} killmove={} ai={} package={:08X} furniture={:08X} at ({:.0f},{:.0f},{:.0f})",
				static_cast<int>(st->GetLifeState()), static_cast<int>(st->GetSitSleepState()), static_cast<int>(st->GetKnockState()), player->IsInKillMove(),
				player->IsAIEnabled(), pkg ? pkg->GetFormID() : 0, furniture ? furniture->GetFormID() : 0, player->GetPositionX(), player->GetPositionY(),
				player->GetPositionZ());
		}
		if (g_seat) {
			out += std::format("; seat held on {:08X}", g_seat->vehicle);
		}
		if (g_nudge) {
			out += std::format("; spot by {:08X} pending", g_nudge->marker);
		}
		return out;
	}
}
