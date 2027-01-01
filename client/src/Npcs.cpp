#include "Npcs.h"
#include <atomic>
#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <format>
#include <set>
#include <sstream>
#include <string>

#include "BrawlBodies.h"
#include "Coop.h"
#include "Corpses.h"
#include "DeathRelay.h"
#include "FurnitureEntry.h"
#include "Gates.h"
#include "KnockHoldRules.h"
#include "LeveledPick.h"
#include "AssaultRules.h"
#include "Avatars.h"
#include "Harm.h"
#include "Net.h"
#include "PuppetPlace.h"
#include "ServerMadeRules.h"
#include "WireWords.h"
#include "OwnMadeRules.h"
#include "PhantomRules.h"
#include "Story.h"
#include "PuppetRules.h"
#include "PuppetSeat.h"
#include "sk/net/ServerTick.h"
#include "Quests.h"

#include "Locomotion.h"
#include "NewRun.h"
#include "Replica.h"
#include "SafeMove.h"
#include "Spawns.h"
#include "StatePipe.h"
#include "Tune.h"
#include "Vote.h"
#include "Watchdog.h"
#include "Unresolved.h"

#include <algorithm>
#include <cmath>
#include <cstring>
#include <intrin.h>
#include <map>
#include <mutex>
#include <shared_mutex>
#include <unordered_map>
#include <unordered_set>

namespace shieldkin::npcs
{
	namespace
	{
		constexpr std::size_t kMaxPerBatch = 50;         // 23 bytes each: one ~1.2 KB packet
		constexpr double      kReleaseAfter = 2.0;       // seconds without a snapshot -> local AI again
		constexpr double      kNpcDelay = 0.150;         // 15 Hz snapshots: render 2+ intervals behind
		// A new replica runs on our own AI for this long before it's driven: ownership of a just-enabled actor can go
		// to whichever game reports it first and come back here a moment later (m6i: Bjorn's game owned the just-enabled
		// Alduin for 1.3 s; the host's, driven as its replica meanwhile, was parked under a DoNothing package mid-flight
		// and, handed back, never flew to the tower: MQ101 held at 99). A hand-over that sticks waits no longer than this.
		constexpr double      kSettle = 1.5;
		// server-driven NPCs (server-rs/src/simhost.rs, `shieldkin.npc server`): the server simulates them, so they are
		// puppets in every game whatever the NpcPuppet gate says, and never released to local AI (g_lock)
		std::set<std::uint32_t> g_server;
		// MQ101's ride (server-rs/src/carts.rs, `shieldkin.ride hitch`, a fact while the ride lasts): each cart sits at its server-driven
		// horse's hitch every frame (a horse moved by SetPosition does not tow its cart: m6d), so the carts and their seats are where the
		// server's horses are on every screen (g_lock). horse -> (cart, the cart's origin in the horse's frame, its heading less the horse's)
		struct Hitch
		{
			std::uint32_t cart{ 0 };
			float         x{}, y{}, z{}, dyaw{};
		};
		std::map<std::uint32_t, Hitch> g_hitches;
		// (r850) the ride's NPC riders (`shieldkin.ride riders`, a fact as the hitches are): rider -> the cart (or the horse in whose saddle it
		// sits) and its seat in that reference's frame (g_lock)
		struct RiderSeat
		{
			std::uint32_t on{ 0 };
			rideseat::V3  at;
			float         faceDeg{ 0.0f };
		};
		std::map<std::uint32_t, RiderSeat> g_riders;
		// (mq-run round 392, rideseats.rs) the ride's seat table (`shieldkin.ride seats`, a fact sent with the hitch and emptied with it):
		// [party slot] -> the cart and the seat in its frame (g_lock)
		rideseat::SeatTable g_rideSeats{};
		// ([Experimental] FlyState, mq-run round 303) the server's flight state per dragon it flies (`shieldkin.npc fly`, server flystate.rs:
		// a fact stream, latest wins, every 2 s and on change, replayed on join): held here until its actor is loaded (under g_lock)
		struct FlyLine
		{
			int    state{ 0 };
			double at{ 0.0 };
		};
		std::map<std::uint32_t, FlyLine> g_fly;
		// (round 307, FlyerSight) g_fly's forms for any thread (the pilot's people list): its own lock, never held with g_lock's callers waiting
		std::mutex              g_flyFormsLock;
		std::set<std::uint32_t> g_flyForms;
		double                         g_hitchLogAt = 0.0;
		// (r860, `shieldkin.ride own`, a fact) the players ride apart on carts of their own (server owncarts.rs): any thread
		std::atomic<bool> g_rideOwn{ false };
		// (r860, [Experimental] CartKeyframed) the carts this game keyframed: cart -> the 3D it was done on (identity only, never
		// dereferenced: compared with the cart's Get3D() each frame) and its own motion type to put back (-1: none read) (g_lock)
		struct CartKey
		{
			std::uintptr_t node{ 0 };
			int            motion{ -1 };
		};
		std::map<std::uint32_t, CartKey> g_cartKeys;
		// The first rigid body's motion type in a 3D (-1: none).
		int MotionOf(RE::NiAVObject* a_root)
		{
			int out = -1;
			RE::BSVisit::TraverseScenegraphCollision(a_root, [&](RE::bhkNiCollisionObject* a_col) {
				auto* wob = a_col ? a_col->body.get() : nullptr;
				auto* brb = wob ? netimmerse_cast<RE::bhkRigidBody*>(wob) : nullptr;
				auto* rb = brb ? static_cast<RE::hkpRigidBody*>(brb->referencedObject.get()) : nullptr;
				if (!rb) {
					return RE::BSVisit::BSVisitControl::kContinue;
				}
				out = static_cast<int>(rb->motion.type.get());
				return RE::BSVisit::BSVisitControl::kStop;
			});
			return out;
		}
		// (round 13) the server's reference scale of a server-driven NPC (`shieldkin.npc server`'s `FORM:S`): shared state, so every game
		// shows the server's, never its own console's (sim-ragdoll-knock-scaled, round 12: the scene's `setscale 1.25` left the host's
		// Orgnar at actor scale 1.287 and Bjorn's and Freya's at 1.030 under a 3D root of 1.287: their bones written at the wrong scale).
		// g_lock. Each NPC's refScale before the server's first change is kept, put back when the server's list stops scaling it.
		std::map<std::uint32_t, float>         g_scaleWant;
		std::map<std::uint32_t, std::uint16_t> g_scaleOrig;
		std::map<std::uint32_t, double>        g_scaleTried;
		// (KeepServerScale) a copy of g_scaleWant in hundredths under its own lock (written by OnModEvent with g_lock held; read alone)
		std::mutex                             g_keepLock;
		std::map<std::uint32_t, std::uint16_t> g_keepWant;
		std::map<std::uint32_t, std::pair<std::uint16_t, float>> g_scaleSeen;  // refScale and the root's local scale last seen (the watch)
		constexpr double      kEdgeLife = 0.5;  // (NpcEdges) an attack/bow/cast start not played within this is consumed unplayed (an event's expiry)

		// (NpcEdges) the authority's side: each actor's last action bits and attack state, and its toggle (kNpcAction)
		struct ActionTrack
		{
			std::uint8_t bits{ 0 };
			int          attackState{ 0 };
			bool         toggle{ false };
		};
		std::map<std::uint32_t, ActionTrack> g_track;  // game thread (Sample)
		double NowSeconds()
		{
			return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		}

		struct Replica
		{
			// (r769, [Experimental] PuppetTeleportSnap) a step no movement type makes in its time is shown as a jump (sk/net/Interp.h IsTeleport)
			sk::net::SnapshotBuffer buf{ kNpcDelay, gates::Get().puppetTeleportSnap };
			puppet::JumpTaken       jumpTaken{};       // (PuppetTeleportSnap) the jump of its stream this copy took, and the near side it was put at
			std::uint32_t           jumps{ 0 };        // (PuppetTeleportSnap) jumps taken, for the log's bound
			std::uint32_t           nearer{ 0 };       // (r772, PuppetTeleportSnap) nearer near sides that came late, for the log's bound
			bool                    onWorld{ false };  // buf runs on the world's clock (a server-driven NPC: BufNow)
			// (the writers, round 14: Delphine jittered 10-20 units every 0.1 s in every game's trace) what moved it between two of our
			// writes (anything but us: its own AI, the engine's controller) and how far the stream itself stepped, over the report's window
			RE::NiPoint3            wrote{};
			bool                    hasWrote{ false };
			RE::FormID              body{ 0 };  // (r1100, LivingPlace) the actor that shows a placed character here: its own reference or the body made for it
			float                   driftMax{ 0.0f }, driftSum{ 0.0f }, streamMax{ 0.0f }, streamSum{ 0.0f };
			std::uint32_t           driftN{ 0 }, driftOver{ 0 };
			double                  lastRecv{ 0.0 };
			double                  firstRecv{ 0.0 };  // when its authority's data began (kSettle)
			std::uint8_t            flags{ 0 };
			bool                    restrained{ false };  // we put it in replica mode (undo on release)
			bool                    moving{ false };
			bool                    drawn{ false };  // weapon state last applied here
			std::uint8_t            lastFlags{ 0 };   // for rising edges of attack/bow/cast
			std::uint32_t           flagsTick{ 0 };   // (NpcEdges) the batch tick the flags are from: an older batch's flags are ignored
			double                  flagsAt{ 0.0 };
			bool                    bodyOwned{ false };  // (GetUpGlide) the server's ragdoll had it: the next puppet write glides from where the engine left it
			double                  glideAt{ -1.0 };     // when the puppet took it back (KnockHoldRules.h GlideLeft)
			sk::net::Vec3           glide{};             // the actor's place minus the server's at the take-over (units)
			float                   warpPrev{ -1.0f };   // (round 15, KnockHoldRules.h WarpStep) the get-up warp's weight applied last frame (< 0: not warping)
			float                   warpGap{ 0.0f };     // its gap to the server's place when it began (units), logged at its end
			float                   warpTurn{ 0.0f };    // and its heading gap (degrees)
			float                   dropGap{ -1.0f };    // (round 17, DropShare) the get-up's height over the server's place at its start (< 0: none yet)
			double                  dropAt{ 0.0 };
			float                   dropPrev{ 0.0f };
			int                     followFrames{ 0 };  // (round 18, KnockHoldRules.h FollowsBody) frames the reference followed the body this ragdoll
			sk::net::Corrector      corr;             // (Corrections) the rendered error left to blend away   // (NpcEdges) when they last changed here: an edge older than kEdgeLife isn't played
			std::uint32_t           furniture{ 0 };  // what the authority says it's using
			double                  furnitureTried{ 0.0 };  // last activation attempt (retry every 2 s)
			double                  furnitureNamedAt{ 0.0 };  // (PuppetSeatAtMarker) when the authority's furniture for it became this one
			double                  seatWaitSaid{ -1.0 };  // (PuppetSeatAtMarker) the naming whose held-back entry was logged
			bool                    seatPending{ false };    // (PuppetSeatHeld) a change of the authority's furniture held until its tick
			bool                    seatPendServer{ false }; // ... stamped with the server's tick (a server NPC's batch)
			std::uint32_t           seatPendFurn{ 0 };       // ... its furniture
			std::uint32_t           seatPendTick{ 0 };       // ... its stamp
			double                  seatPendAt{ 0.0 };       // ... when it arrived here
			const char*             seatPendSrc{ "" };       // ... the stream's field or the furn fact
			double                  unmetAt{ 0.0 };          // (r1020) no body here: next said to the funnel at
			bool                    seatAsked{ false };      // (FurnHeldUntilNamed) the ledger's seat was asked for, once
			std::uint32_t           fieldFurn{ 0 };          // the authority's furniture as it last came (the gym's `sfurn`: the server's timeline)
			std::uint32_t           space{ 0 };   // where the authority has it
			double                  fetchTried{ 0.0 };  // last time it was brought here (see Fetch)
			double                  reparkTried{ 0.0 };  // last time its own package was taken away again (see Parked)
			std::uint32_t           reparks{ 0 };
			RE::TESObjectCELL*      cell{ nullptr };   // where it was last frame here
			double                  cellAt{ 0.0 };     // when it last changed cell here
			// (r1150, GridLineNoHold) that cell's facts (the pointer above is only ever compared: its cell may be gone), the 3D of the last pass, and a
			// grid line crossed without a hold: watched for as long as the hold would have been
			puppet::CellSeen        cellSeen{};
			const void*             cell3d{ nullptr };
			double                  crossedAt{ -1.0 };
			const void*             crossed3d{ nullptr };
			double                  restrainAt{ 0.0 };  // (NpcPuppet) unrestrained to take a seat: restrained again by then
			double                  activatedAt{ 0.0 };   // its last seat activation here
			double                  holdingSince{ 0.0 };  // holding its furniture without sitting on it since (0: not)
			double                  letGoAt{ -1e9 };      // its last let-go of a furniture the server does not say (PuppetRules.h FurnitureAction)
			std::uint32_t           leaveAsked{ 0 };       // (r1042, SeatLeaveEnds) the furniture its exit was asked for and it has not left yet
			std::uint32_t           seatTries{ 0 };       // activations since it last sat (the log's count)
			double                  combatHeld{ 0.0 };    // (the server's fights) StatePipe wants it in combat here: last said then
			double                  deadAt{ 0.0 };        // first seen dead here (LogCorpse once, 3 s later)
			double                  enteredAt{ -100.0 };  // the last engine furniture entry started here (EntryAllowed, LetGoAllowed)
			double                  placeHeldLogAt{ -100.0 };  // PlaceRule's last held write, logged (10 s apart)
			double                  placeByCellLogAt{ -100.0 };  // (r1055, PlaceByCell) the last far jump written, logged (1 s apart)
			int                     flyShown{ -1 };            // (FlyState) the flight state its graph was last driven to (-1: not yet, read the engine's)
			double                  flyTried{ -100.0 };        // (FlyState) the last graph event sent, refused or not
			std::uint32_t           flyRefused{ 0 };           // (FlyState) events its graph refused (logged, the first few)
			bool                    flyReachSaid{ false };     // (FlyState) "written at any distance" logged once
			bool                    flyHeld{ false };          // (FlyState) its allowFlying is ours (put back when the server lets it go)
			std::string_view        flySent;                   // (FlyGraphOwn) the last event sent (a literal of FlyGraphEvent)
			bool                    flyTaken{ false };         // (FlyGraphOwn) whether the graph took it
			int                     flyEngine{ -1 };           // (FlyGraphOwn) the engine's flyState last frame
			double                  flySince{ 0.0 };           // (FlyGraphOwn) when it entered it
			float                   flyMoved{ 0.0f }, flyMovedMax{ 0.0f };  // (FlyGraphOwn) moved between our writes, in this state
			std::uint32_t           flyFrames{ 0 };
			RE::NiPoint3            flyFrom, flyWrote;         // (FlyGraphOwn) at the largest: where it stood, and our last write before it
			bool                    localDeathLogged{ false };  // a server NPC seen dead here while the server has it alive (logged once)
			bool                    corpseLogged{ false };
			double                  talkHeld{ 0.0 };      // (Talk.cpp) our player's conversation with it holds its pose: last said then
			// (UnloadedAtServer) where the server last said it has it: the newest of its batch (our space) and `shieldkin.npc place` (elsewhere)
			std::uint32_t           placeSpace{ 0 };
			sk::net::Vec3           placePos{};
			double                  placeAt{ -1.0 };      // (< 0: never said)
			double                  unloadedSince{ -1.0 };  // no 3D here since (< 0: has it)
			double                  unloadedMoved{ -100.0 };  // our last move of its unloaded copy
			std::uint32_t           unloadedMovedTo{ 0 };     // (r1124) the space that move put it in (0: none yet)
			double                  unloadedParked{ -100.0 };
			std::uint32_t           unloadedMoves{ 0 };
			std::uint32_t           awayMoves{ 0 };  // (AwayAtServer) our moves of its loaded copy to the server's place
			// (AwayHold, mq-run round 218) when our frames first saw its 3D loaded (< 0: no 3D), our last away move, the moves in a row the
			// engine undid (PuppetRules.h AwayStreak), and the hold's log (once per hold)
			double                  loadedSince{ -1.0 };
			double                  awayMoved{ -1000.0 };
			std::uint32_t           awayStreak{ 0 };
			double                  attachedSince{ -1.0 };  // (r1126) since when its cell is attached here (< 0: it is not)
			bool                    awayHeldLogged{ false };
			double                  slippedAt{ -10.0 }, pickNoted{ -10.0 };  // (r962) the last lines said of a slipped hold, a package of its own
			bool                    slotEmpty{ false };                       // (r962) its run-once slot was found empty, and said
			double                  stillLoad{ -2.0 };  // (AwayStill, round 220) the loadedSince of the load we silenced it in
		};
		constexpr double kSitWindow = puppet::kSitWindow;  // a seat held this long without the sit is taken again
		// (the server's fights) a restrained actor does not take a new fight from StartCombat (only the host's wolves, in combat from the
		// save before they were restrained, ever showed fighting: batch-1109-1751 and -2235): unrestrained this long for it, then again
		constexpr double kFightWindow = 2.0;

		// (r962, PuppetSlotsHeld) DoNothing under the run-once slot too: replica::Silence's lies in that slot only, and whatever empties it (a
		// process level change, EndInterruptPackage) left the NPC on its story package. The engine's own writer of the base slot (+0x64D750).
		void ParkBase(RE::Actor* a_actor)
		{
			if (!gates::Get().puppetSlotsHeld || !REL::Module::IsVR() || !a_actor || a_actor->IsDead()) {
				return;  // (flat: the writer's address is VR 1.4.15's)
			}
			auto* process = a_actor->GetActorRuntimeData().currentProcess;
			auto* pkg = RE::TESForm::LookupByID<RE::TESPackage>(replica::kDoNothing);
			if (!process || !pkg || process->currentPackage.package == pkg) {
				return;
			}
			using Put_t = void (*)(RE::AIProcess*, RE::TESPackage*, RE::Actor*);
			static const REL::Relocation<Put_t> put{ REL::Offset(0x64D750) };
			put(process, pkg, a_actor);
		}
		// Every hold of an NPC in this file: silenced, and nothing of its own under it.
		void HoldStill(RE::Actor* a_actor, bool a_restrain)
		{
			replica::Silence(a_actor, a_restrain);
			ParkBase(a_actor);
		}
		// (r962, PuppetHeldAcrossLoad) from a save's load until kAfterLoadHold after the first pass of Update behind it (any thread reads it)
		std::atomic<bool> g_afterLoad{ false };
		double            g_afterLoadAt = -1.0;  // (g_lock) the first pass after it
		// (r1034, PuppetHeldAcrossSwap) the actors (this game's own form ids) this client has taken down, rebased or shown again and not restrained
		// since. Its own leaf lock, held for the set alone, never around an engine call: the guards read it on engine threads. The count
		// spares them the lock whenever no window is open (nearly always).
		std::shared_mutex                 g_swapLock;
		std::unordered_map<std::uint32_t, bool> g_swapHeld;  // -> down: not shown again by us yet
		std::atomic<std::size_t>          g_swapCount{ 0 };
		bool SwapOpen(std::uint32_t a_form)
		{
			if (g_swapCount.load(std::memory_order_acquire) == 0) {
				return false;
			}
			std::shared_lock v(g_swapLock);
			return g_swapHeld.contains(a_form);
		}
		bool SwapDown(std::uint32_t a_form)
		{
			std::shared_lock v(g_swapLock);
			const auto       it = g_swapHeld.find(a_form);
			return it != g_swapHeld.end() && it->second;
		}
		void OpenSwap(std::uint32_t a_form, bool a_down)
		{
			std::unique_lock v(g_swapLock);
			g_swapHeld.insert_or_assign(a_form, a_down);
			g_swapCount.store(g_swapHeld.size(), std::memory_order_release);
		}
		void CloseSwap(std::uint32_t a_form)
		{
			std::unique_lock v(g_swapLock);
			g_swapHeld.erase(a_form);
			g_swapCount.store(g_swapHeld.size(), std::memory_order_release);
		}
		void ForgetSwaps()
		{
			std::unique_lock v(g_swapLock);
			g_swapHeld.clear();
			g_swapCount.store(0, std::memory_order_release);
		}
		// (r1036, PuppetHeldFirstFrames) our pass's word on each actor it has met with its 3D here, by this game's own form id, for one AIProcess:
		// replaced whole at the end of every pass (MeetFirst). And what the guards did with one no pass had met: let through, or refused.
		// Leaf locks both, held for the maps alone, never around an engine call or a log line: the guards take them on engine threads.
		enum FirstCall { kFirstUpdate, kFirstPick, kFirstEvaluate, kFirstReset, kFirstPut, kFirstCalls };
		struct Word
		{
			const RE::AIProcess* process{ nullptr };
			puppet::PassWord     word{ puppet::PassWord::kNone };
		};
		struct FirstSeen
		{
			std::uint32_t ran[kFirstCalls]{}, refused[kFirstCalls]{};
			int           life{ 0 };
			double        since{ -1.0 };   // the pass that first found it here
			bool          said{ false };   // the red line, once per actor and load
		};
		std::shared_mutex                            g_wordLock;
		std::unordered_map<std::uint32_t, Word>      g_words;
		std::mutex                                   g_firstLock;
		std::unordered_map<std::uint32_t, FirstSeen> g_first;
		// (r1079) PuppetRules.h RoadLines, one per kind of line, so that a busy kind never spends another's; a leaf lock (any engine thread)
		std::mutex        g_roadLock;
		puppet::RoadLines g_endedLines, g_resetLines, g_putLines;
		bool SayRoad(puppet::RoadLines& a_lines, const RE::Actor* a_actor, const void* a_from)
		{
			const auto       road = static_cast<std::uint32_t>(reinterpret_cast<std::uintptr_t>(a_from) - REL::Module::get().base());
			std::scoped_lock l(g_roadLock);
			return a_lines.Say(a_actor->GetFormID(), road);
		}
		std::atomic<bool>                            g_loading{ false };  // kPreLoadGame to kPostLoadGame
		puppet::PassWord WordOn(const RE::Actor* a_actor)
		{
			std::shared_lock v(g_wordLock);
			const auto       it = g_words.find(a_actor->GetFormID());
			return it != g_words.end() && it->second.process == a_actor->GetActorRuntimeData().currentProcess ? it->second.word : puppet::PassWord::kNone;
		}
		void ForgetWords()
		{
			{
				std::unique_lock v(g_wordLock);
				g_words.clear();
			}
			std::scoped_lock l(g_firstLock);
			g_first.clear();
		}
		constexpr double  kAfterLoadHold = 10.0;  // s: a copy whose 3D comes later than the first pass is alive for a frame before ours sees it

		// (r913, evidence for the probe puppet-mind-servers; the gym fails a scene on this line since r962: gamerun.py) the fault itself: a
		// package this game's engine gave a server NPC. (r962: 5000, not 200: a launch's later scenes had run out of lines, and passed.)
		void NotePicked(RE::Actor* a_actor, const RE::TESPackage* a_pkg)
		{
			static std::atomic<std::uint32_t> s_picked{ 0 };
			if (s_picked.fetch_add(1, std::memory_order_relaxed) < 5000) {
				const auto* st = a_actor->AsActorState();
				logger::info("npcs: the server's NPC {:08X} '{}' was on its own package {:08X} here: this game's engine picked a package for it (type {}, life state {})",
					a_actor->GetFormID(), a_actor->GetName(), a_pkg->GetFormID(), static_cast<int>(a_pkg->packData.packType.get()), st ? static_cast<int>(st->GetLifeState()) : -1);
			}
		}

		std::size_t g_reparked = 0, g_unparked = 0;  // since the last report (game thread)
		// the server's take-overs (`shieldkin.npc server`): restrained this frame, no pop
		std::vector<std::uint32_t> g_lostNow;      // the server took these over (`shieldkin.npc server`): restrain at once (under g_lock)

		// A replica's own package comes back whenever the engine evaluates its packages again: a scene starting or
		// stopping, a stage that changes a package's conditions, the story's EvaluatePackage. Its AI then paths on
		// its own while we warp it every frame. (m6h, m6ab and 10-24: stage 70's Scene.Start 000CD68E / Scene.Stop
		// 000BECD4 0004679B gave Tullius his travel package 000AA7D8 back in Bjorn's game, where he's the host's
		// replica; its path manager read a path that wasn't there (MovementPathManagerArbiter, SkyrimVR.exe+1116B82,
		// [null+0x82]) and the game crashed, three times, always there.) Parked again here; false while it isn't, and
		// then it isn't warped: an actor whose own AI is pathing is left to it for that frame.
		bool Parked(RE::Actor* a_actor, Replica& a_r, double a_now);

		// (r1042, SeatLeaveEnds; PuppetSeat.h LeaveHow) out of the furniture it holds: the exit first, the engine's at-once form if that never ended
		void LeaveFurniture(RE::Actor* a_actor, Replica& a_r, std::uint32_t a_using, double a_now)
		{
			const bool atOnce = puppetseat::LeaveHow(gates::Get().seatLeaveEnds, a_r.leaveAsked, a_using) == puppetseat::Out::kNow;
			if (atOnce) {
				logger::info("npcs: {} ({:08X}) furniture {:08X}: its exit never ended, {:.1f} s after it was asked: out at once (SeatLeaveEnds)", a_actor->GetName(),
					a_actor->GetFormID(), a_using, a_now - a_r.letGoAt);
			}
			a_actor->StopInteractingQuick(atOnce);
			a_r.leaveAsked = a_using;
			a_r.letGoAt = a_now;
		}

		// ([Experimental] FlyState, mq-run round 303) A puppet dragon the server flies (`shieldkin.npc fly`, held in g_fly): its graph is driven
		// to the server's flight state one event a step (PuppetRules.h FlyStep: TakeOff, HoverStart, HoverToCruise, FlyStopDefault,
		// BeginLand, LandEnd, all dragonbehavior.hkx's own), its own take-off held off while the server has it on the ground
		// (ActorState2::allowFlying, the bit Actor::CanFly reads), and its pose is the stream's (written every frame by the caller, PlaceRule's
		// flyer reach). Called from Update (the main thread, under g_lock) with the actor looked up this frame; nothing is kept but its form id.
		// Let go by the server (`-1`), its allowFlying is put back once. OPEN (not decompiled): whether the engine's flight procedure still
		// steers it between our writes (the write each frame wins the frame), and whether a graph event alone moves the engine's flyState.
		// (r969, FlyGraphOwn) the drive by the graph's own transitions (PuppetRules.h FlyGraphEvent), and one line per engine state it was in:
		// how far something else moved the body between our writes there (it must stand where the server says in every state).
		void DriveFlightGraph(RE::Actor* a_actor, std::uint32_t a_form, Replica& a_r, double a_now, int a_want, int a_engine)
		{
			if (a_r.flyEngine != a_engine) {
				if (a_r.flyEngine < 0) {
					logger::info("npcs: {} ({:08X}) the server flies it (state {}); its graph here is in {} (engine flyState {}): driven from the server (FlyState)",
						a_actor->GetName(), a_form, a_want, a_engine, a_engine);
				} else {
					logger::info("npcs: {} ({:08X}) flight body: engine flyState {} -> {} after {:.1f} s (the server's state {}, by '{}'); in {} moved between our writes mean {:.1f} max {:.1f} over {} frames, from ({:.0f},{:.0f},{:.0f}) to ({:.0f},{:.0f},{:.0f})",
						a_actor->GetName(), a_form, a_r.flyEngine, a_engine, a_now - a_r.flySince, a_want, a_r.flySent, a_r.flyEngine,
						a_r.flyFrames ? a_r.flyMoved / a_r.flyFrames : 0.0f, a_r.flyMovedMax, a_r.flyFrames, a_r.flyWrote.x, a_r.flyWrote.y, a_r.flyWrote.z,
						a_r.flyFrom.x, a_r.flyFrom.y, a_r.flyFrom.z);
				}
				a_r.flyEngine = a_engine, a_r.flySince = a_now, a_r.flySent = {};
				a_r.flyMoved = a_r.flyMovedMax = 0.0f, a_r.flyFrames = 0;
			}
			const auto event = puppet::FlyGraphEvent(a_engine, a_want);
			if (event.empty() || !puppet::FlySendNow(event == a_r.flySent, a_r.flyTaken, a_now - a_r.flyTried)) {
				return;
			}
			const bool again = event == a_r.flySent;
			a_r.flyTried = a_now, a_r.flySent = event;
			a_r.flyTaken = a_actor->NotifyAnimationGraph(RE::BSFixedString(std::string(event).c_str()));
			if (a_r.flyTaken || !again) {
				logger::info("npcs: {} ({:08X}) flight {} -> {}: '{}' {} (the server's state {}; engine flyState {})", a_actor->GetName(), a_form, a_engine,
					a_want, event, a_r.flyTaken ? "played" : "refused by its graph, asked again", a_want, a_engine);
			}
		}

		void DriveFlight(RE::Actor* a_actor, std::uint32_t a_form, Replica& a_r, double a_now)
		{
			auto* st = a_actor ? a_actor->AsActorState() : nullptr;
			if (!st || !gates::Get().flyState || !a_actor->Is3DLoaded() || a_actor->IsDead()) {
				return;
			}
			const auto it = g_fly.find(a_form);
			if (it == g_fly.end()) {
				if (a_r.flyHeld) {
					st->actorState2.allowFlying = 1;  // (the server let it go: its engine's flight is its own again)
					a_r.flyHeld = false, a_r.flyShown = -1, a_r.flyEngine = -1;
				}
				return;
			}
			const int want = it->second.state;
			const bool allow = puppet::FlyAllowOwn(want);
			if (st->actorState2.allowFlying != static_cast<std::uint32_t>(allow ? 1 : 0)) {
				st->actorState2.allowFlying = allow ? 1 : 0;
			}
			a_r.flyHeld = true;
			if (gates::Get().flyGraphOwn) {
				DriveFlightGraph(a_actor, a_form, a_r, a_now, want, static_cast<int>(st->GetFlyState()));
				return;
			}
			if (a_r.flyShown < 0) {
				a_r.flyShown = puppet::FlyShownOf(static_cast<int>(st->GetFlyState()));
				logger::info("npcs: {} ({:08X}) the server flies it (state {}); its graph here is in {} (engine flyState {}): driven from the server (FlyState)",
					a_actor->GetName(), a_form, want, a_r.flyShown, static_cast<int>(st->GetFlyState()));
			}
			const auto step = puppet::FlyStep(a_r.flyShown, want);
			if (step.event.empty() || a_now - a_r.flyTried < puppet::kFlyRetry) {
				return;
			}
			a_r.flyTried = a_now;
			const bool taken = a_actor->NotifyAnimationGraph(RE::BSFixedString(std::string(step.event).c_str()));
			if (taken) {
				logger::info("npcs: {} ({:08X}) flight {} -> {}: '{}' played (the server's state {}; engine flyState {})", a_actor->GetName(), a_form, a_r.flyShown,
					step.next, step.event, want, static_cast<int>(st->GetFlyState()));
				a_r.flyShown = step.next;
			} else {
				if (++a_r.flyRefused <= 8) {
					logger::info("npcs: {} ({:08X}) flight {} -> {}: its graph refused '{}' (engine flyState {}); again in {:.0f} s", a_actor->GetName(), a_form,
						a_r.flyShown, step.next, step.event, static_cast<int>(st->GetFlyState()), puppet::kFlyRetry);
				}
				if (a_r.flyRefused % 3 == 0) {
					a_r.flyShown = -1;  // (refused three times: its graph is not where we thought; read the engine's state again)
				}
			}
		}

		bool Parked(RE::Actor* a_actor, Replica& a_r, double a_now)
		{
			auto* pkg = a_actor->GetCurrentPackage();
			if (!pkg || pkg->GetFormID() == replica::kDoNothing || tune::Get("npcs.repark", 1.0f) == 0.0f) {
				return true;
			}
			if (a_now - a_r.reparkTried < 0.25) {
				++g_unparked;
				return false;
			}
			a_r.reparkTried = a_now;
			const auto own = pkg->GetFormID();
			NotePicked(a_actor, pkg);
			if (gates::Get().replicaAlarmGuard && pkg->packData.packType.get() == RE::PACKAGE_TYPE::kAlarm) {
				// (mq-run round 56: this game's own crime alarm on its copy of someone else's NPC: the alarm and its fight stopped first, or the
				// park gives it straight back and its crime forcegreet runs here; docs/re/crash-mq203-guard-crime-dialogue.md)
				logger::info("npcs: {} ({:08X}) runs this game's own crime alarm {:08X} on a replica: stopped (its owner decides an arrest)", a_actor->GetName(),
					a_actor->GetFormID(), own);
				a_actor->StopAlarmOnActor();
				a_actor->StopCombat();
			}
			HoldStill(a_actor, false);  // (restrained or not stays as it was)
			auto*      cur = a_actor->GetCurrentPackage();
			const bool parked = !cur || cur->GetFormID() == replica::kDoNothing;
			if (++a_r.reparks <= 5 || !parked) {
				logger::info("npcs: {} ({:08X})'s own package {:08X} came back{}; {}", a_actor->GetName(), a_actor->GetFormID(), own,
					a_actor->GetCurrentScene() ? " (in a scene)" : "", parked ? "parked again" : "still its own: not warped while it is");
			}
			parked ? ++g_reparked : ++g_unparked;
			return parked;
		}

		// A replica the authority has near our player whose copy here isn't loaded is somewhere else in this world,
		// where nothing drives it: it's brought here. (m6d: Hadvar walked beside the carts to Helgen in the host's game;
		// in Bjorn's, whose cart never left, he stayed on the road 10,000 units off and was missing in Helgen for
		// 100 s at a time. Ulfric, moved to the cart by the script only where his owner was, never left Windhelm.)
		// Only from somewhere else in our own world: one in another space here (an interior: the inn, Alvor's house) was
		// put there by this game's story (a scene, a package's travel), and moving it across the world is the engine's
		// hazard (m7k: Embry, in the Sleeping Giant in Bjorn's game, brought out to the street every 8 s in his scene;
		// the 11th time Bjorn's game crashed in his character controller 100 ms later; m7g: Hadvar, Alvor, Embry brought
		// out of their houses in the host's game every 5 s, never staying). (npcs.fetchAcross 1: the old way.)
		// The clock a replica's buffer runs on. The server stamps its sim NPCs' batches with its world's time, which the vote holds stop
		// (`all`) or slow (`slow`): theirs run on the world's clock as this game hears the holds (Vote.cpp WorldSeconds, sk/net/WorldWarp.h),
		// so they stand still while the world is held and go on from there after it. On the wall clock they walked on into the hold along
		// their last velocity and then ran the hold's length ahead of their stream (party-talk, batch-1122-0251/86cea94c: Delphine 81
		// units in the host's and Bjorn's games). An owner game's NPCs are stamped with that game's own clock: the wall one.
		double BufNow(const Replica& a_r, double a_now)
		{
			return a_r.onWorld ? vote::WorldSeconds(a_now) : a_now;
		}

		void Fetch(RE::Actor* a_actor, Replica& a_r, double a_now)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!player || a_actor->IsDisabled() || a_now - a_r.fetchTried < 5.0 || a_r.space != replica::SpaceOf(player)) {
				return;  // (disabled here: the story's state, not a lost replica)
			}
			if (replica::SpaceOf(a_actor) != a_r.space && tune::Get("npcs.fetchAcross", 0.0f) == 0.0f) {
				if (a_now - a_r.fetchTried > 60.0) {
					a_r.fetchTried = a_now;
					logger::info("npcs: {} ({:08X}) is in {:08X} here, not our world: left where this game's story has it", a_actor->GetName(),
						a_actor->GetFormID(), replica::SpaceOf(a_actor));
				}
				return;
			}
			const auto p = a_r.buf.Sample(BufNow(a_r, a_now)).pose.rootPos;
			const RE::NiPoint3 at{ p.x, p.y, p.z };
			if (at.GetDistance(player->GetPosition()) > 4096.0f) {
				return;  // (far from us there too: it loads when we get there)
			}
			// (r1069, SafeActorMove) one whose cell is still being read has no race yet, and the engine's move reads it (build 469's crash, the guard
			// 0001B5E3): fetchTried stays, so it is asked again next frame. Until the engine has initialised it nothing here can run it either.
			if (!safemove::Ready(a_actor, player->GetParentCell() != nullptr, "Fetch")) {
				return;
			}
			a_r.fetchTried = a_now;
			const auto from = a_actor->GetPosition();
			safemove::To(a_actor, player, "Fetch");  // into our cell ...
			a_actor->SetPosition(at, true);  // ... where the authority has it
			logger::info("npcs: {} ({:08X}) wasn't loaded here, at ({:.0f},{:.0f},{:.0f}); brought to the authority's ({:.0f},{:.0f},{:.0f})", a_actor->GetName(),
				a_actor->GetFormID(), from.x, from.y, from.z, at.x, at.y, at.z);
		}

		// (r1150, GridLineNoHold) What a run can count, and a crash be tied to: cell changes written on and held (by reason), and whether the 3D of one
		// written on stayed the same for as long as the hold would have been. Game thread, under g_lock.
		struct CellCounts
		{
			std::uint32_t                                                               crossed{ 0 }, held{ 0 }, kept{ 0 }, lost{ 0 }, said{ 0 };
			std::array<std::uint32_t, static_cast<std::size_t>(puppet::CellHold::kCount)> why{};
		};
		CellCounts g_cells;

		void NoteCellChange(std::uint32_t a_formId, Replica& a_r, const puppet::CellSeen& a_to, puppet::CellHold a_hold, const void* a_3d, double a_now)
		{
			++g_cells.why[static_cast<std::size_t>(a_hold)];
			const bool on = a_hold == puppet::CellHold::kNone;
			const auto n = on ? ++g_cells.crossed : ++g_cells.held;
			if (on) {
				a_r.crossedAt = a_now, a_r.crossed3d = a_3d;
			}
			if (n <= 20 || n % 100 == 0) {
				logger::info("npcs: cell line: {:08X} {:08X} -> {:08X}: {} ({} of these so far, GridLineNoHold)", a_formId, a_r.cellSeen.cell, a_to.cell,
					on ? std::string("written on, its 3D and controller up") : std::format("held {:.0f} s: {}", puppet::kCellSettle, puppet::CellHoldWhy(a_hold)), n);
			}
		}

		void WatchCrossed(RE::Actor* a_actor, std::uint32_t a_formId, Replica& a_r, double a_now)
		{
			if (a_r.crossedAt < 0.0) {
				return;
			}
			const bool  has = a_actor->Is3DLoaded();
			const void* now3d = has ? a_actor->Get3D() : nullptr;
			const bool  controller = a_actor->GetCharController() != nullptr;
			if (!has || now3d != a_r.crossed3d || !controller) {
				if (++g_cells.lost <= 50 || g_cells.lost % 100 == 0) {
					logger::info("npcs: cell line: {:08X} CHANGED {:.3f} s after it was written on into {:08X}: 3D {}, controller {} ({} so far, GridLineNoHold)", a_formId,
						a_now - a_r.crossedAt, a_r.cellSeen.cell, !has ? "gone" : now3d != a_r.crossed3d ? "another one" : "the same", controller ? "up" : "gone", g_cells.lost);
				}
				a_r.crossedAt = -1.0;
			} else if (a_now - a_r.crossedAt >= puppet::kCellSettle) {
				++g_cells.kept;
				a_r.crossedAt = -1.0;
			}
		}

		// (r904, [Experimental] AwayNoAi; PuppetRules.h AiRule) The local form ids whose engine AI this rule switched off (g_lock): a server
		// NPC's copy this game does not show is never this game's AI. Kept apart from the replicas: it outlives the server's list (the
		// player leaves co-op: on again) and is put right around a save (OnSaveGame: the bit is not written into a save).
		std::unordered_set<std::uint32_t> g_aiOff;
		void SetAi(RE::Actor* a_actor, bool a_on, const char* a_why)
		{
			const auto id = a_actor->GetFormID();
			a_actor->EnableAI(a_on);
			if (a_on) {
				g_aiOff.erase(id);
			} else {
				g_aiOff.insert(id);
			}
			static std::uint32_t s_said = 0;
			if (++s_said <= 60 || s_said % 200 == 0) {
				logger::info("npcs: no AI here: {} ({:08X}) engine AI {} ({}); {} held off now (AwayNoAi)", a_actor->GetName(), id, a_on ? "on again" : "off", a_why, g_aiOff.size());
			}
		}
		// ([Experimental] UnloadedAtServer, PuppetRules.h UnloadedRule; mq-run round 64) A server NPC's copy with no 3D here is put where the
		// server has it, and its own package parked: this game's engine never walks it on its own (leg 7: every game's own Delphine, left at
		// Kynesgrove by the start save, walked home by its low-process package while the server had her in the inn; the compass and every
		// pilot followed that copy for 40 minutes). The move is the engine's own for an unloaded reference (TESObjectREFR::MoveTo_Impl, the
		// Papyrus MoveTo's): an interior is its cell; an exterior is its worldspace's persistent cell, where the engine keeps an unloaded
		// persistent actor (the compass target of leg 7's walking copy read 00000D74). Only a persistent reference (a temporary one is not
		// in memory when its cell is not), never while a load is under way, never under a queued 3D load (its cell attached here).
		// Nothing is kept across frames but form ids and numbers.
		void PlaceUnloaded(RE::Actor* a_actor, Replica& a_r, double a_now)
		{
			if (a_r.unloadedSince < 0.0) {
				a_r.unloadedSince = a_now;
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* ui = RE::UI::GetSingleton();
			if (!player || !player->GetParentCell() || (ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME)) || !a_actor->IsPersistent() || a_r.placeSpace == 0) {
				return;
			}
			auto*              cell = a_actor->GetParentCell();
			const auto         mine = replica::SpaceOf(a_actor);
			const RE::NiPoint3 to{ a_r.placePos.x, a_r.placePos.y, a_r.placePos.z };
			const bool         sameSpace = mine == a_r.placeSpace;
			const float        off = sameSpace ? a_actor->GetPosition().GetDistance(to) : 0.0f;
			const bool         byUs = a_r.placeSpace == replica::SpaceOf(player) && player->GetPosition().GetDistance(to) <= puppet::kLoadedReach;
			auto*              pkg = a_actor->GetCurrentPackage();
			const bool         own = pkg && pkg->GetFormID() != replica::kDoNothing;
			const auto         act = puppet::UnloadedRule(a_actor->IsDisabled(), cell && cell->IsAttached(), a_r.placeAt < 0.0 ? -1.0 : a_now - a_r.placeAt,
						a_now - a_r.unloadedSince, sameSpace, off, byUs, a_now - a_r.unloadedMoved, own, a_now - a_r.unloadedParked,
						puppet::Crossed(gates::Get().unloadedCrossesAtOnce, a_r.unloadedMovedTo, a_r.placeSpace));
			if (act == puppet::Unloaded::kLeave) {
				return;
			}
			if (act == puppet::Unloaded::kPark) {
				a_r.unloadedParked = a_now;
				HoldStill(a_actor, false);
				return;
			}
			RE::TESObjectCELL*  into = nullptr;
			RE::TESWorldSpace*  world = nullptr;
			if (auto* ws = RE::TESForm::LookupByID<RE::TESWorldSpace>(a_r.placeSpace)) {
				world = ws, into = ws->persistentCell;
			} else if (auto* c = RE::TESForm::LookupByID<RE::TESObjectCELL>(a_r.placeSpace); c && c->IsInteriorCell()) {
				into = c;
			}
			if (into && !safemove::Ready(a_actor, true, "PlaceUnloaded")) {
				return;  // (r1069: unloadedMoved stays: asked again next frame)
			}
			a_r.unloadedMoved = a_now, a_r.unloadedMovedTo = a_r.placeSpace;
			if (!into) {
				if (a_r.unloadedMoves++ % 20 == 0) {
					logger::info("npcs: unloaded copy: {} ({:08X}) has no 3D here and the server has it in {:08X}, a space this game has no cell for: left", a_actor->GetName(),
						a_actor->GetFormID(), a_r.placeSpace);
				}
				return;
			}
			const auto from = a_actor->GetPosition();
			safemove::Into(a_actor, into, world, to, "PlaceUnloaded");  // (TESObjectREFR::MoveTo_Impl, the Papyrus MoveTo's own)
			a_r.unloadedParked = a_now;
			HoldStill(a_actor, false);
			if (++a_r.unloadedMoves <= 10 || a_r.unloadedMoves % 20 == 0) {
				logger::info("npcs: unloaded copy: {} ({:08X}) has no 3D here: put at the server's place ({:.0f},{:.0f},{:.0f}) in {:08X} from ({:.0f},{:.0f},{:.0f}) in {:08X}{} (UnloadedAtServer, move {})",
					a_actor->GetName(), a_actor->GetFormID(), to.x, to.y, to.z, a_r.placeSpace, from.x, from.y, from.z, mine,
					sameSpace ? std::format(", {:.0f} units off", off) : std::string(", another space"), a_r.unloadedMoves);
			}
		}

		// ([Experimental] AwayAtServer, PuppetRules.h AwayRule; mq-run round 79) A server NPC's copy loaded here, in our player's space, while
		// the server has it in another space (no batch of it comes here): put at the server's place with the engine's own move for a
		// reference (TESObjectREFR::MoveTo_Impl, the Papyrus MoveTo's), which takes it out of our loaded cells. Leg 9: every game's Delphine
		// walked out of the Sleeping Giant to its own Esbern while the server had her inside. Never a body made here (AwayMovable), never under a loading
		// menu, never while our player talks with it or it fights here. Nothing kept across frames but form ids and numbers.
		// (r1126) A temporary reference (AwayMovesTemp): only as AwayTempReady says, and never touched after the engine's move but through a
		// counted pointer: in a cell that is not loaded the engine may let it go.
		std::uint32_t g_playerCell = 0;    // our player's cell, and since when (game thread)
		double        g_playerCellAt = 0.0;
		bool PlaceAway(RE::Actor* a_actor, Replica& a_r, double a_now)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* ui = RE::UI::GetSingleton();
			if (!player || !player->GetParentCell() || (ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME)) || !puppet::AwayMovable(a_actor->IsPersistent(), a_actor->GetFormID(), gates::Get().awayMovesTemp) || a_r.placeSpace == 0) {
				return false;
			}
			const auto mine = replica::SpaceOf(a_actor);
			// ([Experimental] AwayHold) not while its 3D load may still be finishing, and not again once the engine undid our moves twice in a
			// row: the cross-cell move raced the engine's queued 3D load (SkyrimVR.exe+02756A9, docs/re/crash-queued-character-cell.md)
			const bool   hold = gates::Get().awayHold;
			const double sinceLoaded = !hold ? 1e9 : (a_r.loadedSince < 0.0 ? 0.0 : a_now - a_r.loadedSince);
			const auto   streak = hold ? a_r.awayStreak : 0u;
			// (r904, AwayNoAi) its engine AI is off before the move, so the engine cannot undo it: nothing is left to this game's engine
			// (r1126: a temporary one's too; it moves with its AI off or not at all)
			const bool noAi = gates::Get().awayNoAi && !replica::StoryKeepsAiOff(a_actor->GetFormID());
			if (!a_actor->IsPersistent()) {
				const auto*  dest = RE::TESForm::LookupByID<RE::TESObjectCELL>(a_r.placeSpace);
				const double still = a_r.attachedSince < 0.0 ? 0.0 : a_now - (std::max)(a_r.attachedSince, g_playerCellAt);
				if (!puppet::AwayTempReady(gates::Get().awayNoAi, dest && dest->IsInteriorCell(), corpses::ComesBack(quests::ToServer(a_actor->GetFormID())), still)) {
					return false;  // (it stands where it is: AwayStill silences it)
				}
			}
			const auto act = puppet::AwayRule(a_actor->IsDisabled(), a_r.placeAt < 0.0 ? -1.0 : a_now - a_r.placeAt, mine != a_r.placeSpace, a_now - a_r.lastRecv,
				a_now - a_r.unloadedMoved, a_now - a_r.talkHeld < 10.0, a_actor->IsInCombat(), sinceLoaded, streak, noAi);
			if (act != puppet::Away::kPlace) {
				if (hold && streak >= puppet::kAwayMaxStreak && a_now - a_r.unloadedMoved < puppet::AwayHoldOff(noAi) && !a_r.awayHeldLogged && mine != a_r.placeSpace) {
					a_r.awayHeldLogged = true;
					if (noAi) {
						if (a_actor->IsAIEnabled()) {
							SetAi(a_actor, false, "back in our cells after our moves: held, never run here");
						}
						logger::warn("npcs: away copy: {} ({:08X}) is back in our cells after {} moves in a row with its engine AI off (something else moved it: a script, a load): held here with no AI, moved again in {:.0f} s; the server has it in {:08X} (AwayNoAi)",
							a_actor->GetName(), a_actor->GetFormID(), streak, puppet::AwayHoldOff(noAi), a_r.placeSpace);
					} else {
						logger::info("npcs: away copy: {} ({:08X}) is back in our cells after {} moves in a row (the engine undid them): left to this game's engine for {:.0f} s; the server has it in {:08X} (AwayHold)",
							a_actor->GetName(), a_actor->GetFormID(), streak, puppet::kAwayHoldOff, a_r.placeSpace);
					}
				}
				return false;
			}
			RE::TESObjectCELL* into = nullptr;
			RE::TESWorldSpace* world = nullptr;
			if (auto* ws = RE::TESForm::LookupByID<RE::TESWorldSpace>(a_r.placeSpace)) {
				world = ws, into = ws->persistentCell;
			} else if (auto* c = RE::TESForm::LookupByID<RE::TESObjectCELL>(a_r.placeSpace); c && c->IsInteriorCell()) {
				into = c;
			}
			if (into && !safemove::Ready(a_actor, true, "PlaceAway")) {
				return false;  // (r1069: unloadedMoved stays: asked again next frame)
			}
			a_r.unloadedMoved = a_now, a_r.unloadedMovedTo = a_r.placeSpace;
			if (!into) {
				return false;
			}
			a_r.awayStreak = puppet::AwayStreak(a_r.awayStreak, a_now - a_r.awayMoved);
			a_r.awayMoved = a_now;
			a_r.awayHeldLogged = false;
			if (noAi && a_actor->IsAIEnabled()) {
				SetAi(a_actor, false, "moved to the server's place: the move's re-evaluation finds no AI");
			}
			const RE::NiPoint3 to{ a_r.placePos.x, a_r.placePos.y, a_r.placePos.z };
			const auto         from = a_actor->GetPosition();
			// (r1126) its name and id before the move, and the actor held across it: nothing reads a_actor after it
			const RE::NiPointer<RE::Actor> held(a_actor);
			const std::string              name = a_actor->GetName();
			const auto                     id = a_actor->GetFormID();
			safemove::Into(a_actor, into, world, to, "PlaceAway");
			if (++a_r.awayMoves <= 10 || a_r.awayMoves % 20 == 0) {
				logger::info("npcs: away copy: {} ({:08X}) was loaded here at ({:.0f},{:.0f},{:.0f}) in {:08X}; the server has it in {:08X}: put at its place ({:.0f},{:.0f},{:.0f}) (AwayAtServer, move {}, {} in a row, loaded {:.1f} s)",
					name, id, from.x, from.y, from.z, mine, a_r.placeSpace, to.x, to.y, to.z, a_r.awayMoves, a_r.awayStreak,
					a_r.loadedSince < 0.0 ? 0.0 : a_now - a_r.loadedSince);
			}
			return true;
		}

		// A horse by its race (the cart horses aren't flagged as mounts: m6h's "0 mounts on our AI" while Bjorn's died).
		bool IsHorse(RE::Actor* a_actor)
		{
			auto* race = a_actor->GetRace();
			return a_actor->IsAMount() || (race && race->HasKeywordString("ActorTypeHorse"));
		}

		struct ActionStats
		{
			std::uint32_t sent[3]{}, accepted[3]{}, kills{ 0 }, drawnAtAttack{ 0 }, puppetCalmed{ 0 };
		};
		ActionStats g_actions;  // attack, bow, cast (game thread)
		// recursive: this module holds it around engine calls that send events synchronously (ActivateRef, KillImmediate, Disable, PlaceObjectAtMe,
		// RemoveItem ...), and engine sinks read through it on the same thread (npcs::IsReplica from the death, activate and furniture sinks:
		// a std::mutex threw 'resource deadlock would occur' and killed the game, gym 2026-11-01). Re-entrant calls only read.
		// tools/test/test_sink_reentrancy.py checks it.
		std::recursive_mutex                          g_lock;
		std::map<std::uint32_t, Replica>    g_replicas;

		// (mq-run round 50) The readers the engine's sinks call (IsReplica, IsServerDriven, ServerSaysDead) never wait on g_lock from
		// another thread: an event can come from a thread other than the game's (an AI job's furniture exit), with its source's lock held,
		// while the game thread holds g_lock in Update around an engine call that sends the same event. 97ff8f6e leg 0 (batch-1126-0950):
		// Freya's game thread waited in npcs::Update -> furniture::Enter (+0x5DDE30) -> the furniture event's SendEvent (+0x6878D0 ->
		// +0x6991B0, ScriptEventSourceHolder +0x528) on the source's spin lock for the whole leg, its holder (a sink on another thread)
		// waiting on g_lock (docs/re/hang-furniture-event-lock.md). A reader that cannot take g_lock at once reads this copy, written
		// under g_lock at the end of every change (Publish) and read under its own leaf lock, never held around an engine call.
		std::shared_mutex                              g_viewLock;
		std::unordered_map<std::uint32_t, bool>        g_viewReplicas;  // form -> the server says dead
		std::unordered_set<std::uint32_t>              g_viewServer;
		void Publish();
		struct PublishOnExit
		{
			~PublishOnExit() { Publish(); }
		};
		void Publish()  // (g_lock held)
		{
			std::unique_lock v(g_viewLock);
			g_viewReplicas.clear();
			for (const auto& [f, r] : g_replicas) {
				g_viewReplicas.emplace(f, (r.flags & sk::net::kNpcDead) != 0);
			}
			g_viewServer.clear();
			g_viewServer.insert(g_server.begin(), g_server.end());
		}

		// (r847, NoLocalAi; PuppetRules.h InCoop) a server took this game in and the player has not left on purpose: a lost connection, a
		// reconnect or a server restart is no reason to run NPCs
		std::atomic<bool> g_session{ false };
		struct Unspoken
		{
			double since{ 0.0 };   // held here since (our clock)
			double tried{ -1.0 };  // the last time it was parked
			bool   said{ false };
			double judged{ -1.0 };  // (r1012) when RefuseOwnMade last decided on it; a held one is judged again (its quest may end)
			bool   ownSaid{ false };
			double askNext{ 0.0 };  // (r1043) held for this long before the server's words on it are asked for again
			bool          byWord{ false };  // (r1060) a word of the server's stood when it was last judged
			std::uint32_t wordsThen{ 0 };   // ... and how many had come
			std::uint32_t listedAs{ 0 };  // (FreshTakenByAnyHold) the id the server's lists have it under, 0: they do not have it
		};
		std::unordered_map<std::uint32_t, Unspoken> g_unspoken;  // game thread only
		// (coordinator, 25 Dec; ServerMadeRules.h TakesFresh; [Experimental] FreshTakenByAnyHold) A path of ours has restrained the server's
		// a_formId (the id its lists have): a placed copy is held by its restraint from here on, whichever path it was.
		void TakeFresh(std::uint32_t a_formId, servermade::HeldBy a_by)
		{
			if ((servermade::Made(a_formId) || spawns::StandsIn(a_formId, nullptr)) && servermade::TakesFresh(gates::Get().freshTakenByAnyHold, a_by)) {
				spawns::Taken(a_formId);
			}
		}
		struct OwnAway
		{
			std::uint32_t base{};
			std::uint32_t overQuest{};  // (r1030) the quest the server had over that made it (the server's id); 0: another reason
			double        asked{ -1.0 };  // (r1043) that quest is not over any more: when the server's own of it was first asked for, and when next
			double        askNext{ 0.0 };
			bool          awaiting{ false };  // (r1060) not judged by this server's word yet
		};
		std::unordered_map<std::uint32_t, OwnAway> g_ownAway;  // (r1012, g_lock) this game's own characters put away: form -> base

		// This game's own form id (never an id of the server's lists: spawns::Body; tools/test/test_server_made_lookups.py)
		RE::Actor* LocalActor(std::uint32_t a_localForm) { return RE::TESForm::LookupByID<RE::Actor>(a_localForm); }

		// (r1014, class AB, [Experimental] AdoptAliasHolder; ServerMadeRules.h) the characters the server's quests created, by the server's id
		// (FDxxxxxx): the alias the server names each by, and the body it has here
		struct Named
		{
			servermade::AliasName  name{};
			bool                   listed{ false };    // in the server's list now
			double                 leftAt{ 0.0 };      // when it left it
			double                 missingAt{ -1.0 };  // streamed where our player would see it, with no body here, since
			bool                   noBodySaid{ false };
			std::uint32_t          holder{ 0 };        // the adopted actor's own form id
			double                 enabledAt{ -1e9 };  // (step A2) when we last enabled it, for the server
			bool                   enableSaid{ false };
		};
		std::map<std::uint32_t, Named> g_named;      // (g_lock)
		std::map<std::uint32_t, servermade::AliasName> g_castNames;  // (r1023, g_lock) every one named this session, listed now or not
		double                         g_adoptNext{ 0.0 };  // (g_lock)

		std::uint32_t BaseOf(RE::Actor* a_actor)
		{
			const auto* b = a_actor->GetBaseObject();
			return b ? b->GetFormID() : 0u;
		}

		// (r1043, class AY, OwnMadeExtra; OwnMadeRules.h ExtraOf; g_lock held) whether the server has its own of every character a_actor may be, and
		// this screen lacks none of them. a_said: who, for the log.
		ownmade::Extra ExtraHere(RE::Actor* a_actor, const story::Needs& a_needs, std::string& a_said)
		{
			return ownmade::ExtraOf(gates::Get().ownMadeExtra, a_needs.makers, [&](const ownmade::Maker& a_m) {
				const servermade::AliasName name{ a_m.quest, a_m.alias };
				std::uint32_t               id = 0;
				for (const auto& [f, n] : g_castNames) {
					const auto now = g_named.find(f);
					if (n == name && (!id || (now != g_named.end() && now->second.listed))) {
						id = f;  // (an alias filled again has a new number: the one in the server's list now)
					}
				}
				auto* body = id ? CastBody(id) : nullptr;
				if (body == a_actor && id) {
					return ownmade::Theirs::kMissing;  // (it is the body itself, not adopted yet)
				}
				const auto t = ownmade::TheirsOf(id != 0, statepipe::LedgerValue(sk::net::state::Cls::kEnable, id), statepipe::LedgerValue(sk::net::state::Cls::kDeath, id), body != nullptr);
				a_said += std::format("{}{:08X}@{:08X}.{} {}", a_said.empty() ? "" : ", ", id, a_m.quest, a_m.alias, t == ownmade::Theirs::kOff ? "off or dead there" : "with its body here");
				return t;
			});
		}

		// (r1012, class AA; OwnMadeRules.h Decide) what is to be done with a character of this game's own making, held here a_heldFor s.
		struct Judged
		{
			ownmade::Fate  fate{};
			ownmade::Seen  seen{};
			ownmade::Extra extra{ ownmade::Extra::kNo };
			story::Needs   needs{};
			std::string    theirs{};
		};
		Judged JudgeOwnMade(RE::Actor* a, double a_heldFor, bool a_awaits)
		{
			Judged      j;
			const auto* base = a->GetActorBase();
			auto&       s = j.seen;
			j.needs = story::WhoNeeds(a);
			s.runtime = true;
			s.named = spawns::AnyNetId(a) != 0 || spawns::CopyOf(a).placed;
			s.ourOwn = a == RE::PlayerCharacter::GetSingleton() || avatars::IsBody(a);
			s.dead = a->IsDead();
			s.playerCommanded = harm::CommandedByPlayer(a);
			// (MQ105's phantoms are Quests.cpp KeepPhantoms' to show or put away; any other summon has a master who may be the story's)
			const bool summoned = BaseOf(a) == phantoms::kPhantomBase || a->GetCommandingActor();
			s.kept = !base || a->IsPlayerTeammate() || summoned;
			s.unique = base && (base->IsUnique() || base->IsEssential() || a->IsEssential());
			s.overMade = j.needs.overMade;
			s.questHolds = j.needs.quest;
			s.encounterHolds = j.needs.encounter;
			s.mount = a->IsAMount();
			s.storyMakes = j.needs.makes || s.mount;
			s.awaitsWord = a_awaits;  // (r1060)
			j.extra = s.mount || a_awaits ? ownmade::Extra::kNo : ExtraHere(a, j.needs, j.theirs);  // (r1043)
			s.extra = j.extra == ownmade::Extra::kYes;
			j.fate = ownmade::Decide(gates::Get().refuseOwnMade, g_session.load(std::memory_order_relaxed), s, a_heldFor);
			return j;
		}

		// (r1012, class AA, RefuseOwnMade) true when it was put away (disabled, never deleted; the list being walked must not be the engine's:
		// Disable changes it)
		bool PutAwayOwnMade(std::uint32_t a_form, Unspoken& a_u, double a_heldFor)
		{
			if (!servermade::Runtime(a_form) || a_heldFor < ownmade::kGrace || a_heldFor < a_u.askNext) {
				return false;
			}
			const bool awaits = story::AwaitsWord();
			const auto words = gates::Get().ownMadeAwaitsWord ? story::WordsHeard() : 0u;
			if (!ownmade::JudgeNow(a_heldFor, a_u.judged, a_u.byWord, awaits, words != a_u.wordsThen)) {
				return false;
			}
			auto* a = LocalActor(a_form);
			if (!a) {
				return false;
			}
			a_u.judged = a_heldFor, a_u.byWord = !awaits, a_u.wordsThen = words;
			const auto  verdict = JudgeOwnMade(a, a_heldFor, awaits);
			const auto& [fate, s, extra, needs, theirs] = verdict;
			if (ownmade::WaitsForWord(extra, a_heldFor)) {
				a_u.judged = -1.0, a_u.askNext = a_heldFor + ownmade::kWordAgain;  // (named, and its fact is on its way: asked again soon)
				return false;
			}
			const auto at = a->GetPosition();
			if (!ownmade::PutsAway(fate)) {
				if (fate == ownmade::Fate::kHeld && !a_u.ownSaid) {
					a_u.ownSaid = true;
					logger::warn("own-made: {:08X} '{}' (base {:08X}) at ({:.0f},{:.0f},{:.0f}) is this game's own and the server never made it, but the story may need it: held, not put away ({})",
						a_form, a->GetName(), BaseOf(a), at.x, at.y, at.z, (needs.quest || needs.makes) ? needs.who : s.kept ? "a follower or a summon" : s.unique ? "unique or essential, and no quest the server has over is known to make it" : "a mount");
				}
				return false;
			}
			g_ownAway[a_form] = { BaseOf(a), fate == ownmade::Fate::kExtra ? 0u : needs.overQuest, -1.0, 0.0, fate == ownmade::Fate::kNoWord };
			if (a->IsInCombat()) {
				a->StopCombat();
			}
			a->Disable();
			logger::info("own-made: {:08X} '{}' (base {:08X}) at ({:.0f},{:.0f},{:.0f}) is this game's own, the server never made it and no other game has it: put away, {} (RefuseOwnMade)",
				a_form, a->GetName(), BaseOf(a), at.x, at.y, at.z, fate == ownmade::Fate::kEncounter ? "a world encounter's: " + needs.who : fate == ownmade::Fate::kExtra ? "the server has its own: " + theirs + " (OwnMadeExtra)" : fate == ownmade::Fate::kNoWord ? "no server's word stands here now: judged when it comes (OwnMadeAwaitsWord)" : needs.overMade ? needs.who : "no quest that may still need it makes it" + needs.found);
			return true;
		}

		// (r1012, g_lock held) the player has left co-op: what was put away is this game's again.
		void ShowOwnMade()
		{
			for (const auto& [f, w] : g_ownAway) {
				auto* a = LocalActor(f);
				if (a && ownmade::ShownAgain(true, BaseOf(a) == w.base, a->IsDisabled())) {
					a->Enable(false);
				}
			}
			g_ownAway.clear();
		}

		// (r1030, g_lock held, game thread) the server no longer has the quest over that made one put away: shown again, held and judged anew.
		// (r1043, OwnMadeExtra) but not one the server has its own of: that one stays away, whatever the quest does.
		void ShowOwnMadeOfQuests(double a_now)
		{
			if (g_ownAway.empty()) {
				return;
			}
			const bool heard = story::OverHeard(), awaits = story::AwaitsWord();
			for (auto it = g_ownAway.begin(); it != g_ownAway.end();) {
				const auto f = it->first;
				if (auto& w = it->second; w.awaiting) {  // (r1060) this server has not been heard on it yet
					if (awaits || a_now < w.askNext) {
						++it;
						continue;
					}
					auto* own = LocalActor(f);
					if (!own || BaseOf(own) != w.base || !own->IsDisabled()) {
						it = g_ownAway.erase(it);  // (gone, or standing: judged as any other, HoldUnspoken)
						continue;
					}
					const auto j = JudgeOwnMade(own, ownmade::kAgain, false);
					w.asked = w.asked < 0.0 ? a_now : w.asked;
					if (ownmade::WaitsForWord(j.extra, a_now - w.asked)) {
						w.askNext = a_now + ownmade::kWordAgain;
						++it;
						continue;
					}
					if (ownmade::PutsAway(j.fate)) {
						w = { w.base, j.fate == ownmade::Fate::kExtra ? 0u : j.needs.overQuest };
						logger::info("own-made: {:08X} '{}' stays away: the server's word is here: {} (OwnMadeAwaitsWord)", f, own->GetName(),
							j.fate == ownmade::Fate::kExtra ? "it has its own: " + j.theirs : j.needs.overMade || j.needs.encounter ? j.needs.who : "no quest that may still need it makes it");
						++it;
						continue;
					}
					logger::info("own-made: shown again: {:08X} '{}': the server's word is here, and it is the server's or the story may need it ({}) (OwnMadeAwaitsWord)", f, own->GetName(), j.needs.who);
					it = g_ownAway.erase(it);
					own->Enable(false);
					continue;
				}
				if (!ownmade::ShownForQuest(it->second.overQuest, heard, story::OverThere(it->second.overQuest)) || a_now < it->second.askNext) {
					++it;
					continue;
				}
				auto* a = LocalActor(f);
				if (a && gates::Get().ownMadeExtra && !a->IsAMount() && BaseOf(a) == it->second.base) {
					auto& away = it->second;
					away.asked = away.asked < 0.0 ? a_now : away.asked;
					away.askNext = a_now + ownmade::kWordAgain;
					std::string theirs;
					const auto  extra = ExtraHere(a, story::WhoNeeds(a), theirs);
					if (extra == ownmade::Extra::kYes) {
						logger::info("own-made: {:08X} '{}' stays away: the server no longer has {:08X} over, and it has its own: {} (OwnMadeExtra)", f, a->GetName(), away.overQuest, theirs);
						away.overQuest = 0;
					}
					if (extra == ownmade::Extra::kYes || ownmade::WaitsForWord(extra, a_now - away.asked)) {
						++it;
						continue;
					}
				}
				const auto w = it->second;
				it = g_ownAway.erase(it);
				if (a && ownmade::ShownAgain(true, BaseOf(a) == w.base, a->IsDisabled())) {
					a->Enable(false);
					logger::info("own-made: shown again: {:08X} '{}': the server no longer has {:08X} over (OwnMadeServerWord)", f, a->GetName(), w.overQuest);
				}
			}
		}
		std::unordered_set<std::uint32_t> g_ourHolds;  // (g_lock) local form ids our hold restrained: released once when the player leaves co-op

		// (r847, NoLocalAi; PuppetRules.h HoldsUnspoken) the actors loaded here the server has not named: held, never run. Still reported
		// (Sample: not a replica, not the server's), so the server learns of them and drives them; its list takes them from here.
		void HoldUnspoken(double a_now)
		{
			const bool gate = gates::Get().noLocalAi, session = g_session.load(std::memory_order_relaxed);
			auto*      lists = RE::ProcessLists::GetSingleton();
			auto*      player = RE::PlayerCharacter::GetSingleton();
			if (!gate || !session || !lists || !player) {
				return;
			}
			ShowOwnMadeOfQuests(a_now);  // (before the lists are walked: Enable changes them)
			std::unordered_set<std::uint32_t> seen;
			const auto hold = [&](RE::Actor* a) {
				if (a->IsDisabled() && g_ownAway.contains(a->GetFormID())) {
					return;  // (r1012: put away; its 3D is still on its way down)
				}
				const auto id = a->GetFormID();
				// (r1010) a server-made character's copy is listed by its NetId: NetIdOf knows only the ones this game announced
				const bool made = gates::Get().puppetServerMade;
				const auto copy = made && servermade::Runtime(id) ? spawns::CopyOf(a) : spawns::Copy{};
				const auto wire = !servermade::Runtime(id) ? id : made ? copy.net : spawns::NetIdOf(a);
				const bool listed = wire != 0 && (g_replicas.contains(wire) || g_server.contains(wire));
				const bool named = servermade::LeftToPuppetPath(made, listed, copy.fresh);
				if (!a->Is3DLoaded() || !puppet::HoldsUnspoken(gate, session, a == player, avatars::IsBody(a), a->IsDead(), named)) {
					return;
				}
				seen.insert(id);
				auto& u = g_unspoken[id];
				u.listedAs = listed ? wire : 0u;  // (a fresh copy the lists have: held here until a path of ours restrains it)
				const auto* pkg = a->GetCurrentPackage();
				const bool  parked = u.tried >= 0.0 && pkg && pkg->GetFormID() == replica::kDoNothing && !a->IsInCombat();
				if (parked || (u.tried >= 0.0 && a_now - u.tried < 0.25)) {
					return;
				}
				if (u.tried < 0.0) {
					u.since = a_now;
				}
				const bool first = u.tried < 0.0;
				u.tried = a_now;
				if (a->IsInCombat()) {
					a->StopCombat();
				}
				HoldStill(a, first);
				g_ourHolds.insert(id);
			};
			for (auto* list : { &lists->highActorHandles, &lists->middleHighActorHandles }) {
				for (auto& handle : *list) {
					if (auto ptr = handle.get(); ptr) {
						hold(ptr.get());
					}
				}
			}
			for (auto it = g_unspoken.begin(); it != g_unspoken.end();) {
				if (!seen.contains(it->first)) {
					it = g_unspoken.erase(it);  // named by the server, dead, or unloaded (held again at its next load)
					continue;
				}
				if (PutAwayOwnMade(it->first, it->second, a_now - it->second.since)) {
					it = g_unspoken.erase(it);
					continue;
				}
				if (!it->second.said && a_now - it->second.since > 5.0) {
					it->second.said = true;
					auto* a = LocalActor(it->first);
					if (servermade::SaysOfHeld(gates::Get().freshTakenByAnyHold, it->second.listedAs != 0) == servermade::HeldSays::kNamedNoStream) {
						// (the gym's bar reads this line: tools/linux/gym/gamerun.py UNSTREAMED)
						logger::warn("no-local-ai: the server's {:08X} (this game's {:08X} '{}') is named and placed here, and in {:.0f} s with its 3D up no stream of it "
									 "was applied and no list came: held where it was placed by this hold alone (a fault: this screen shows it standing there)",
							it->second.listedAs, it->first, a ? a->GetName() : "?", a_now - it->second.since);
					} else {
						logger::warn("no-local-ai: {:08X} {} held here {:.0f} s and the server has not named it (a server bug: no driver and not kept)", it->first,
							a ? a->GetName() : "?", a_now - it->second.since);
					}
				}
				++it;
			}
		}

		// (r1014, g_lock held, game thread) four times a second, and at once after a new list: which actor here is the body of each character the
		// server's quests created. The alias is asked every time: another holder, an emptied alias or a hold of the server's changes the answer.
		void AdoptHolders(double a_now)
		{
			if (a_now < g_adoptNext) {
				return;
			}
			g_adoptNext = a_now + 0.25;
			if (g_named.empty()) {
				spawns::Adopt({});
				return;
			}
			const bool            gate = gates::Get().adoptAliasHolder;
			auto*                 player = RE::PlayerCharacter::GetSingleton();
			const auto            mySpace = replica::SpaceOf(player);
			spawns::Adopted       all;
			std::set<std::uint32_t> taken;  // (one actor is one character's body)
			for (const bool listed : { true, false }) {
				for (auto it = g_named.begin(); it != g_named.end();) {
					auto& [id, n] = *it;
					if (n.listed != listed) {
						++it;
						continue;
					}
					bool  held = false;
					auto* holder = quests::AliasHolder(n.name.quest, n.name.alias, held);
					if (holder && (holder->IsDeleted() || taken.contains(holder->GetFormID()))) {
						holder = nullptr;
					}
					const auto what = servermade::BodyOf(gate, held, holder != nullptr, holder && servermade::Runtime(holder->GetFormID()));
					if (!servermade::KeepsName(n.listed, what == servermade::BodyIs::kHolder && holder->IsDead(), a_now - n.leftAt)) {
						if (n.holder) {
							g_ourHolds.insert(n.holder);  // (held by HoldUnspoken from here; released when the player leaves co-op)
						}
						it = g_named.erase(it);
						continue;
					}
					const auto r = g_replicas.find(id);
					// (its batches come only to games in its space: OnBatch)
					const bool here = r != g_replicas.end() && r->second.placeAt >= 0.0 && a_now - r->second.placeAt < 3.0 &&
					                  player && mySpace != 0 && r->second.placeSpace == mySpace &&
					                  servermade::Shows(spawns::ReachOf(player, mySpace, r->second.placeSpace, r->second.placePos.x, r->second.placePos.y));
					if (what == servermade::BodyIs::kHolder) {
						taken.insert(holder->GetFormID());
						all.emplace(id, RE::NiPointer<RE::TESObjectREFR>(holder));
						n.missingAt = -1.0;
						if (n.holder != holder->GetFormID()) {
							n.holder = holder->GetFormID();
							n.enabledAt = -1e9, n.enableSaid = false;
							if (r != g_replicas.end()) {
								r->second.restrained = false;  // (another body: held from its first frame, as a new one is)
								r->second.hasWrote = false;
								r->second.loadedSince = -1.0;
							}
							logger::info("npcs: {:08X}@{:08X}.{} adopted: this game's {:08X} '{}' is the server's", id, n.name.quest, n.name.alias, n.holder, holder->GetName());
						}
						const servermade::Standing st{ .listed = n.listed, .inSight = here, .disabled = holder->IsDisabled(), .dead = holder->IsDead(),
							.ourSwap = leveledpick::OursDown(n.holder), .ledgerOff = statepipe::LedgerValue(sk::net::state::Cls::kEnable, id) == 0, .tried = a_now - n.enabledAt };
						if (servermade::EnablesBody(gate, what, st)) {
							n.enabledAt = a_now;
							ShowHeld(holder, "the server has it standing");
							if (!n.enableSaid) {
								n.enableSaid = true;
								logger::info("npcs: {:08X}@{:08X}.{}: this game's {:08X} was disabled here: enabled, the server has it standing", id, n.name.quest, n.name.alias, n.holder);
							}
						}
					} else {
						n.holder = 0;
						// (r1024) its body is the server's spawn: placed where the stream has it now, and missing until it stands here
						const auto shown = servermade::Shown(what, held && spawns::Lookup(quests::HeldAs(n.name.quest, n.name.alias)) != nullptr);
						if (here && shown == servermade::BodyIs::kNone) {
							spawns::Streamed(id, r->second.placeSpace, RE::NiPoint3{ r->second.placePos.x, r->second.placePos.y, r->second.placePos.z });
						}
						n.missingAt = !here || shown != servermade::BodyIs::kNone ? -1.0 : n.missingAt < 0.0 ? a_now : n.missingAt;
						if (servermade::SaysNoBody(gate, n.listed, shown, n.missingAt < 0.0 ? -1.0 : a_now - n.missingAt, n.noBodySaid)) {
							n.noBodySaid = true;
							const auto what2 = std::format("{:08X}@{:08X}.{}: the server's character has NO BODY here ({})", id, n.name.quest, n.name.alias,
								held ? std::string("the server's spawn is not placed here") : holder ? std::format("the alias has the placed {:08X}", holder->GetFormID()) : std::string("alias empty in this game"));
							// (r1020: one line, the funnel's; its own when the funnel is off or has said it: gamerun.py's bar reads either)
							if (!unresolved::Note("npc server", id, unresolved::Kind::kCannot, what2)) {
								logger::warn("npcs: {}", what2);
							}
						}
					}
					++it;
				}
			}
			spawns::Adopt(std::move(all));
		}

		// (r904, [Experimental] AwayNoAi; PuppetRules.h AiRule) each frame, an actor the server names as its own
		void HoldAi(RE::Actor* a_actor, Replica& a_r, double a_now)
		{
			const auto id = a_actor->GetFormID();
			const bool ours = g_aiOff.contains(id);
			const bool away = a_r.placeSpace != 0 && a_r.placeAt >= 0.0 && a_now - a_r.placeAt <= puppet::kPlaceFresh && replica::SpaceOf(a_actor) != a_r.placeSpace;
			if ((!gates::Get().awayNoAi && !ours) ||
				!puppet::HoldsAiOf(a_actor->IsPersistent(), puppet::AwayMovable(false, id, gates::Get().awayMovesTemp), away, ours)) {
				return;
			}
			if (ours && replica::StoryKeepsAiOff(id)) {
				g_aiOff.erase(id);  // (the story switched it off since: its word, not ours to undo)
				return;
			}
			auto*      cell = a_actor->GetParentCell();
			const bool has3d = a_actor->Is3DLoaded();
			const auto act = puppet::AiRule(gates::Get().awayNoAi, g_session.load(std::memory_order_relaxed), a_actor->IsAIEnabled(), ours, a_actor->IsDead(), has3d,
				cell && cell->IsAttached(), away, a_now - a_r.lastRecv);
			if (act == puppet::Ai::kOff) {
				SetAi(a_actor, false, has3d ? "loaded here, the server has it elsewhere" : "no 3D here: its own package would walk it");
			} else if (act == puppet::Ai::kOn) {
				SetAi(a_actor, true, "shown here again: the puppet path holds it");
			}
		}
		// (r904) What this rule switched off goes back to the game: the player left co-op (a_all), or the server names it no more and it is
		// loaded here (HoldUnspoken holds it: its graph must run). The story's own EnableAI(false) since then stays.
		void ReleaseAi(bool a_all)
		{
			std::erase_if(g_aiOff, [a_all](std::uint32_t f) {
				auto* a = LocalActor(f);
				if (!a_all && (g_server.contains(f) || (a && g_server.contains(ListId(a))))) {  // (r1014: an adopted one is listed by the server's id)
					return false;
				}
				if (!a) {
					return a_all;
				}
				if (!a_all && !a->Is3DLoaded()) {
					return false;
				}
				if (!replica::StoryKeepsAiOff(f)) {
					a->EnableAI(true);
				}
				return true;
			});
		}

		void Release(std::uint32_t a_formId, Replica& a_r)
		{
			if (!puppet::MayReleaseToLocalAi(gates::Get().noLocalAi, g_session.load(std::memory_order_relaxed))) {
				locomotion::Clear(a_formId);  // (r847: it stands, held; HoldUnspoken has it from the next frame)
				if (const auto* a = !a_r.restrained ? nullptr : spawns::Body(a_formId)) {
					g_ourHolds.insert(a->GetFormID());
				}
				a_r.restrained = false;
				return;
			}
			if (!a_r.restrained) {
				return;
			}
			auto* actor = spawns::Body(a_formId);
			if (actor && !sk::net::IsNetId(a_formId)) {
				replica::Unsilence(actor);  // spawned replicas stay silenced: their authority went quiet, not away
			}
			locomotion::Clear(a_formId);
			a_r.restrained = false;
		}

		// (r847, g_lock held) the session's state, once a frame; on the frame the player has left co-op, every NPC our hold restrained is
		// this game's again. One with no 3D now is released at its next load (LetGo): the rest of our lists is the server's word, and goes.
		void TrackSession()
		{
			const bool was = g_session.load(std::memory_order_relaxed), is = puppet::InCoop(was, net::MyId() != 0, net::Left());
			g_session.store(is, std::memory_order_relaxed);
			if (!puppet::ReleasesOurHolds(was, is)) {
				return;
			}
			for (auto& [f, r] : g_replicas) {
				auto* a = spawns::Body(f);
				if (a && r.flyHeld && a->AsActorState()) {
					a->AsActorState()->actorState2.allowFlying = 1;
				}
				if (a && r.restrained) {
					g_ourHolds.insert(a->GetFormID());
				}
				locomotion::Clear(f);
			}
			for (const auto& [f, sc] : g_scaleWant) {
				g_scaleTried[f] = 0.0;  // (its own scale put back, ApplyScales)
			}
			g_scaleWant.clear();
			{
				std::scoped_lock k(g_keepLock);
				g_keepWant.clear();
			}
			{
				std::scoped_lock k(g_flyFormsLock);
				g_flyForms.clear();
			}
			g_fly.clear();
			g_hitches.clear();
			g_replicas.clear();
			g_server.clear();
			g_lostNow.clear();
			g_unspoken.clear();
			g_named.clear();
			g_castNames.clear();
			spawns::Adopt({});  // (r1014: each is this game's own again, by g_ourHolds)
			ShowOwnMade();
			const auto aiOff = g_aiOff.size();
			ReleaseAi(true);  // (r904, AwayNoAi)
			logger::info("no-local-ai: the player left co-op: {} NPC(s) our hold restrained go back to this game, {} with their engine AI switched on again", g_ourHolds.size(), aiOff);
		}

		// (g_lock held) after the player left: each NPC still on our list is released when it is loaded, and forgotten.
		void LetGo()
		{
			if (g_session.load(std::memory_order_relaxed) || g_ourHolds.empty()) {
				return;
			}
			std::erase_if(g_ourHolds, [](std::uint32_t f) {
				auto* a = LocalActor(f);
				if (!a) {
					return f >= 0xFF000000u;  // (a runtime copy is gone for good; a placed one may come back)
				}
				if (!a->Is3DLoaded()) {
					return false;
				}
				if (!a->IsDead()) {
					Replica r;
					r.restrained = true;
					Release(f, r);  // (the one way to local AI: it asks the rule; a story's own restraint stays)
				}
				return true;
			});
		}
	}

	namespace
	{
		std::string FirstCallsSaid(const std::uint32_t (&a_n)[kFirstCalls])
		{
			return std::format("AI update {}x, package pick {}x, EvaluatePackage {}x, package reset {}x, package put {}x", a_n[kFirstUpdate], a_n[kFirstPick], a_n[kFirstEvaluate], a_n[kFirstReset],
				a_n[kFirstPut]);
		}

		// (r1036) what the guards counted of the actors a pass has met now (a_met), and once a second of those it never could (no 3D here)
		void SayFirst(const std::vector<std::uint32_t>& a_met, double a_now)
		{
			static double s_next = 0.0;
			std::vector<std::pair<std::uint32_t, FirstSeen>> ran, refused;
			{
				std::scoped_lock l(g_firstLock);
				const auto       take = [&](std::uint32_t f, FirstSeen& s) {
					if (!s.said && std::ranges::any_of(s.ran, [](auto n) { return n != 0; })) {
						s.said = true;
						ran.emplace_back(f, s);
					}
				};
				for (const auto f : a_met) {
					if (const auto it = g_first.find(f); it != g_first.end()) {
						take(f, it->second);
						if (std::ranges::any_of(it->second.refused, [](auto n) { return n != 0; })) {
							refused.emplace_back(f, it->second);
							std::ranges::fill(it->second.refused, 0u);
						}
					}
				}
				if (a_now >= s_next) {
					s_next = a_now + 1.0;
					for (auto& [f, s] : g_first) {
						if (s.since < 0.0) {
							s.since = a_now;
						} else if (a_now - s.since > 5.0) {
							take(f, s);
						}
					}
				}
			}
			static std::uint32_t s_ran = 0, s_refused = 0;
			for (const auto& [f, s] : ran) {
				const auto* a = LocalActor(f);
				if (a && !avatars::IsBody(a) && s_ran++ < 5000) {
					logger::info("npcs: this game's engine ran {:08X} '{}' before our first pass of it (life state {}, {}): {} (PuppetHeldFirstFrames)", ListId(a), a->GetName(), s.life,
						a->Is3DLoaded() ? "its 3D here" : "no 3D here", FirstCallsSaid(s.ran));
				}
			}
			for (const auto& [f, s] : refused) {
				const auto* a = LocalActor(f);
				if (a && !avatars::IsBody(a) && s_refused++ < 2000) {
					logger::info("npcs: {:08X} '{}' was held from the first engine call that met it until our pass (life state {}); refused: {} (PuppetHeldFirstFrames)", ListId(a), a->GetName(), s.life,
						FirstCallsSaid(s.refused));
				}
			}
		}

		// (r1036, class AO; g_lock held, game thread, the pass's end) our word on every actor with its 3D here. One nobody above has restrained
		// (named with no stream yet) is restrained now; the few left to this game on purpose are said so; from the word on the older rules hold.
		void MeetFirst(double a_now)
		{
			const auto& g = gates::Get();
			auto*       lists = RE::ProcessLists::GetSingleton();
			if (!lists || !g_session.load(std::memory_order_relaxed)) {
				ForgetWords();
				return;
			}
			std::vector<RE::NiPointer<RE::Actor>> here;
			for (auto* list : { &lists->highActorHandles, &lists->middleHighActorHandles }) {
				for (auto& handle : *list) {
					if (auto ptr = handle.get(); ptr && !ptr->IsPlayerRef() && ptr->Is3DLoaded()) {
						here.push_back(std::move(ptr));
					}
				}
			}
			std::unordered_map<std::uint32_t, Word> words;
			std::vector<std::uint32_t>              met;
			for (const auto& ptr : here) {  // (after the walk: a restraint may change the lists)
				auto*       a = ptr.get();
				const auto  form = a->GetFormID();
				const auto  before = WordOn(a);
				const auto* st = a->AsActorState();
				const auto  wire = ListId(a);
				const auto  it = g_replicas.find(wire);
				const bool  named = it != g_replicas.end() || g_server.contains(wire);
				const bool  leave = avatars::IsBody(a) || (!named && !g.noLocalAi) || brawl::bodies::Owns(form) || (it != g_replicas.end() && it->second.restrainAt > 0.0);
				const bool  wait = a->IsDisabled() || SwapOpen(form) || (g.puppetServerMade && servermade::Runtime(form) && spawns::CopyOf(a).fresh) || (it != g_replicas.end() && a_now - it->second.awayMoved < 2.0);
				const auto  first = puppet::FirstMeeting(g.puppetHeldFirstFrames, true, leave, wait, st ? static_cast<int>(st->GetLifeState()) : puppet::kLifeDead, before);
				if (first == puppet::First::kWait) {
					continue;
				}
				if (first == puppet::First::kRestrain) {
					static std::uint32_t s_logged = 0;
					if (++s_logged <= 400) {
						logger::info("npcs: {:08X} '{}' was restrained by nobody in its first pass ({}): restrained now (PuppetHeldFirstFrames)", wire, a->GetName(),
							named ? "the server has it, no stream of it yet" : "not named by the server");
					}
					HoldStill(a, true);
					if (!named) {
						g_ourHolds.insert(form);  // (released when the player leaves, as HoldUnspoken's)
					}
				}
				words.emplace(form, Word{ a->GetActorRuntimeData().currentProcess, first == puppet::First::kLeave ? puppet::PassWord::kLeft : puppet::PassWord::kHeld });
				if (before == puppet::PassWord::kNone) {
					met.push_back(form);
				}
			}
			{
				std::unique_lock v(g_wordLock);
				g_words.swap(words);
			}
			SayFirst(met, a_now);
		}
	}

	std::vector<sk::net::NpcBatch> Sample(std::uint32_t a_tick, bool a_includeReplicas)
	{
		sk::net::NpcBatch batch{ a_tick, 0, {} };
		std::vector<sk::net::NpcBatch> out;
		auto*             player = RE::PlayerCharacter::GetSingleton();
		auto*             lists = RE::ProcessLists::GetSingleton();
		if (!player || !lists) {
			return out;
		}
		batch.space = replica::SpaceOf(player);
		const auto origin = player->GetPosition();
		std::vector<std::pair<float, RE::Actor*>> nearby;
		for (auto& handle : lists->highActorHandles) {
			auto ptr = handle.get();
			auto* a = ptr.get();
			// Load-order refs, plus runtime spawns we announced (NetIds); other dynamic (FF) refs
			// don't exist on other clients.
			if (!a || a == player || !a->Is3DLoaded() || (a->GetFormID() >= 0xFF000000 && spawns::NetIdOf(a) == 0)) {
				continue;
			}
			// (r1011) a run-time actor this game announced and the server drives is in the lists by its NetId: asked by its form id it was
			// echoed back to the server in our batch
			const auto listId = ListId(a);
			if (!a_includeReplicas) {
				std::scoped_lock l(g_lock);
				if (g_replicas.contains(listId) || g_server.contains(listId)) {
					continue;  // someone else is its authority (another game, or the server): never echo their data back
				}
			} else if (gates::Get().hostSkipsServerNpcs) {
				std::scoped_lock l(g_lock);
				if (g_server.contains(listId)) {
					continue;  // (the world host too: the server's own NPCs are never echoed back, [Experimental] HostSkipsServerNpcs)
				}
			}
			nearby.emplace_back(a->GetPosition().GetDistance(origin), a);
		}
		std::sort(nearby.begin(), nearby.end(), [](auto& x, auto& y) { return x.first < y.first; });
		constexpr std::size_t kMaxActors = 400;  // nearest first; beyond this the AOI is the server's job
		for (auto& [dist, a] : nearby) {
			if (out.size() * kMaxPerBatch + batch.npcs.size() >= kMaxActors) {
				break;
			}
			if (batch.npcs.size() >= kMaxPerBatch) {
				out.push_back(batch);
				batch.npcs.clear();
			}
			std::uint8_t flags = 0;
			if (a->IsDead()) flags |= sk::net::kNpcDead;
			if (a->IsInCombat()) flags |= sk::net::kNpcCombat;
			if (auto* st = a->AsActorState(); st && st->IsWeaponDrawn()) flags |= sk::net::kNpcWeaponDrawn;
			if (a->IsSneaking()) flags |= sk::net::kNpcSneaking;
			if (auto* st = a->AsActorState()) {
				using A = RE::ATTACK_STATE_ENUM;
				const auto as = st->GetAttackState();
				if (as == A::kDraw || as == A::kSwing || as == A::kHit || as == A::kNextAttack || as == A::kFollowThrough || as == A::kBash) {
					flags |= sk::net::kNpcAttacking;
				}
				if (as >= A::kBowDraw && as <= A::kBowReleasing) {
					flags |= sk::net::kNpcBow;
				}
			}
			if (a->WhoIsCasting() != 0) flags |= sk::net::kNpcCasting;
			if (gates::Get().npcEdges) {
				// a new action: any of attack/bow/cast rising, or a melee swing starting again inside a combo (the attack state goes back
				// to its draw or swing from a later phase while kNpcAttacking never fell)
				using A = RE::ATTACK_STATE_ENUM;
				const std::uint8_t kinds = flags & (sk::net::kNpcAttacking | sk::net::kNpcBow | sk::net::kNpcCasting);
				auto&              t = g_track[a->GetFormID()];
				const int          as = a->AsActorState() ? static_cast<int>(a->AsActorState()->GetAttackState()) : 0;
				const bool         again = (as == static_cast<int>(A::kDraw) || as == static_cast<int>(A::kSwing)) &&
				                   (t.attackState == static_cast<int>(A::kNextAttack) || t.attackState == static_cast<int>(A::kFollowThrough) ||
				                       t.attackState == static_cast<int>(A::kHit));
				if ((kinds & ~t.bits) != 0 || again) {
					t.toggle = !t.toggle;
				}
				t.bits = kinds;
				t.attackState = as;
				if (t.toggle) flags |= sk::net::kNpcAction;
			}
			const auto    pos = a->GetPosition();
			std::uint32_t furniture = 0;
			if (auto f = a->GetOccupiedFurniture().get(); f && f->GetFormID() < 0xFF000000) {
				furniture = f->GetFormID();
			}
			const std::uint32_t id = a->GetFormID() >= 0xFF000000 ? spawns::NetIdOf(a) : a->GetFormID();
			batch.npcs.push_back({ id, { pos.x, pos.y, pos.z }, a->GetAngleZ(), flags, furniture });
		}
		if (!batch.npcs.empty()) {
			out.push_back(std::move(batch));
		}
		if (g_track.size() > 2048) {
			g_track.clear();  // (bounded: actors long gone; a toggle restarting costs at most one action)
		}
		return out;
	}

	// ([Experimental] PuppetSeatHeld, round 463; PuppetSeat.h) a change of the authority's furniture is held, not applied: applied at its
	// server tick + kSeatHoldTicks by ApplyHeldSeat (every game at the same tick), dropped if reversed before then (npc-place-inn 12-07:
	// Orgnar's 50 ms unseat/reseat blip stood him up in every game). Under g_lock.
	static_assert(puppetseat::kTickHz == sk::net::servertick::kHz);
	void HoldSeat(Replica& r, std::uint32_t a_formId, std::uint32_t a_field, std::uint32_t a_tick, bool a_serverStamp, double a_now, const char* a_src)
	{
		switch (puppetseat::OnField(r.furniture, r.seatPending, r.seatPendFurn, a_field)) {
		case puppetseat::Field::kHold:
			r.seatPending = true, r.seatPendFurn = a_field, r.seatPendTick = a_tick, r.seatPendServer = a_serverStamp, r.seatPendAt = a_now, r.seatPendSrc = a_src;
			logger::info("npcs: {:08X} furniture {:08X} -> {:08X} ({}, tick {}): held to tick {} (PuppetSeatHeld)", a_formId, r.furniture, a_field, a_src, a_tick,
				a_tick + puppetseat::kSeatHoldTicks);
			break;
		case puppetseat::Field::kReversed:
			logger::info("npcs: {:08X} furniture {:08X} -> {:08X} reversed ({}, tick {}) {:.3f} s after it came, before its tick: no change (PuppetSeatHeld)", a_formId,
				r.furniture, r.seatPendFurn, a_src, a_tick, a_now - r.seatPendAt);
			r.seatPending = false;
			break;
		case puppetseat::Field::kSame:
			break;
		}
	}
	void ApplyHeldSeat(Replica& r, std::uint32_t a_formId, double a_now)
	{
		if (!r.seatPending) {
			return;
		}
		double     serverSecs = 0.0;
		const bool synced = r.seatPendServer && net::ServerTickSeconds(&serverSecs);
		if (!puppetseat::ChangeDue(synced, serverSecs, r.seatPendTick, a_now - r.seatPendAt)) {
			return;
		}
		logger::info("npcs: {:08X} furniture {:08X} -> {:08X} ({}, tick {}) applied {:.3f} s after it came, {} (PuppetSeatHeld)", a_formId, r.furniture, r.seatPendFurn,
			r.seatPendSrc, r.seatPendTick, a_now - r.seatPendAt,
			synced ? std::format("server tick {:.1f}", serverSecs * puppetseat::kTickHz) : std::string("no server tick here: from its arrival"));
		r.furniture = r.seatPendFurn;
		r.furnitureNamedAt = a_now;
		r.furnitureTried = 0.0;  // (a try due at once, as the furn fact's)
		r.seatPending = false;
	}

	void OnBatch(const sk::net::NpcBatch& a_batch)
	{
		const double     now = NowSeconds();
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		for (const auto& n : a_batch.npcs) {
			auto& r = g_replicas[n.formId];
			sk::net::Pose p;
			p.tick = a_batch.tick;
			p.rootPos = n.pos;
			p.rootYaw = n.yaw;
			if (const bool world = g_server.contains(n.formId); world != r.onWorld) {
				r.buf.Reset();  // (another authority's clock: the server's world, or an owner game's wall)
				r.onWorld = world;
			}
			r.buf.Push(p, BufNow(r, now));
			if (r.firstRecv == 0.0) {
				r.firstRecv = now;
			}
			r.lastRecv = now;
			// (NpcEdges) the newest batch's flags win: a batch older than the one we have (reordered on the unreliable channel) can't
			// re-raise a swing. Ticks more than 2 s back are a new authority's clock (a hand-over), taken as they come.
			const bool older = r.flagsTick != 0 && a_batch.tick < r.flagsTick && r.flagsTick - a_batch.tick < 90;
			if (!gates::Get().npcEdges || !older) {
				if (r.flags != n.flags) {
					r.flagsAt = now;
				}
				r.flags = n.flags;
				r.flagsTick = a_batch.tick;
				r.fieldFurn = n.furniture;
				// (round 463; PuppetSeat.h; [Experimental] PuppetSeatHeld productionized by r760) held until its server tick, applied by Update
				// (ApplyHeldSeat). Its off path, the batch's value applied at once every batch, is gone.
				HoldSeat(r, n.formId, n.furniture, a_batch.tick, g_server.contains(n.formId), now, "the stream's field");
			}
			r.space = a_batch.space;
			r.placeSpace = a_batch.space, r.placePos = n.pos, r.placeAt = now;
			if ((n.flags & sk::net::kNpcDead) && gates::Get().deathRelay) {
				deathrelay::OnStreamDead(n.formId);  // the dead flag is a fact: held until this game has the actor (DeathRelay.cpp)
			}
		}
	}

	// (the sinks' readers: exact when g_lock is free or already this thread's, else the copy Publish wrote; never a wait on g_lock)
	bool IsReplica(std::uint32_t a_formId)
	{
		if (std::unique_lock l(g_lock, std::try_to_lock); l.owns_lock()) {
			return g_replicas.contains(a_formId);
		}
		std::shared_lock v(g_viewLock);
		return g_viewReplicas.contains(a_formId);
	}

	bool ServerSaysDead(std::uint32_t a_formId)
	{
		if (std::unique_lock l(g_lock, std::try_to_lock); l.owns_lock()) {
			const auto it = g_replicas.find(a_formId);
			return it != g_replicas.end() && (it->second.flags & sk::net::kNpcDead) != 0;
		}
		std::shared_lock v(g_viewLock);
		const auto       it = g_viewReplicas.find(a_formId);
		return it != g_viewReplicas.end() && it->second;
	}

	bool AuthorityFurniture(std::uint32_t a_formId, std::uint32_t* a_furniture)
	{
		if (std::unique_lock l(g_lock, std::try_to_lock); l.owns_lock()) {
			const auto it = g_replicas.find(a_formId);
			if (it == g_replicas.end()) {
				return false;
			}
			*a_furniture = it->second.fieldFurn;
			return true;
		}
		return false;  // (never a wait on g_lock: the gym's look goes without it this once)
	}

	bool ServerFlies(std::uint32_t a_formId)
	{
		std::scoped_lock fl(g_flyFormsLock);
		return g_flyForms.contains(a_formId);
	}

	bool IsServerDriven(std::uint32_t a_formId)
	{
		if (std::unique_lock l(g_lock, std::try_to_lock); l.owns_lock()) {
			return g_server.contains(a_formId);
		}
		std::shared_lock v(g_viewLock);
		return g_viewServer.contains(a_formId);
	}

	namespace
	{
		// (r1011, ServerMadeRules.h) what the shared rule is asked with; CopyOf only for a run-time form, and never under our own locks' wait
		spawns::Copy CopyFor(const RE::TESObjectREFR* a_ref)
		{
			return gates::Get().puppetServerMade && servermade::Runtime(a_ref->GetFormID()) ? spawns::CopyOf(a_ref) : spawns::Copy{};
		}
		template <class Listed>
		bool Servers(const RE::TESObjectREFR* a_ref, const spawns::Copy& a_copy, Listed a_listed)
		{
			return servermade::IsServers(gates::Get().puppetServerMade, g_session.load(std::memory_order_relaxed), a_ref->GetFormID(), a_copy.net, a_copy.placed, a_listed);
		}
	}

	bool IsReplica(const RE::TESObjectREFR* a_ref)
	{
		return a_ref && Servers(a_ref, CopyFor(a_ref), [](std::uint32_t a_id) { return IsReplica(a_id); });
	}

	bool IsServerDriven(const RE::TESObjectREFR* a_ref)
	{
		return a_ref && Servers(a_ref, CopyFor(a_ref), [](std::uint32_t a_id) { return IsServerDriven(a_id); });
	}

	void HoldAcrossSwap(RE::TESObjectREFR* a_ref, const char* a_why, bool a_down)
	{
		auto* actor = a_ref ? a_ref->As<RE::Actor>() : nullptr;
		if (!actor || actor->IsPlayerRef() || avatars::IsBody(actor) || !gates::Get().puppetHeldAcrossSwap || !g_session.load(std::memory_order_relaxed)) {
			return;
		}
		// (opened for one the server has not named yet too: it may be named while it is down. The guards ask whose it is each time.)
		OpenSwap(actor->GetFormID(), a_down);
		static std::atomic<std::uint32_t> s_logged{ 0 };
		if (s_logged.fetch_add(1, std::memory_order_relaxed) < 400) {
			const auto* st = actor->AsActorState();
			logger::info("npcs: {:08X} held through our own swap from here ({}; life state {}) (PuppetHeldAcrossSwap)", actor->GetFormID(), a_why, st ? static_cast<int>(st->GetLifeState()) : -1);
		}
	}

	void ShowHeld(RE::TESObjectREFR* a_ref, const char* a_why)
	{
		if (!a_ref) {
			return;
		}
		// (one not disabled: the Enable does nothing, +0x2A9890 tests that first; a window of ours on it may close now)
		if (a_ref->IsDisabled() || SwapOpen(a_ref->GetFormID())) {
			HoldAcrossSwap(a_ref, a_why);
			auto* actor = a_ref->As<RE::Actor>();
			auto* st = actor && !actor->IsPlayerRef() && !avatars::IsBody(actor) ? actor->AsActorState() : nullptr;
			if (st) {
				// the bits themselves, as Replica.h InCallLift: a disabled actor has no AIProcess (its Disable freed it) and nothing to stop
				const int  life = static_cast<int>(st->GetLifeState());
				const bool server = IsServerDriven(a_ref) || IsReplica(a_ref);
				if (const int to = puppet::LifeBeforeShown(gates::Get().puppetHeldAcrossSwap, g_session.load(std::memory_order_relaxed), server, life); to != life) {
					st->actorState1.lifeState = static_cast<RE::ACTOR_LIFE_STATE>(to);
				}
			}
		}
		a_ref->Enable(false);
	}

	bool HoldForWord(RE::Actor* a_actor, const char* a_why, bool a_tracked)
	{
		if (!a_actor || (SwapOpen(a_actor->GetFormID()) && SwapDown(a_actor->GetFormID()))) {
			return false;  // (LeveledPick has it down: its window, closed by its own ShowHeld)
		}
		HoldAcrossSwap(a_actor, a_why, a_tracked);
		return SwapOpen(a_actor->GetFormID());
	}

	void WordDone(std::uint32_t a_localForm)
	{
		if (a_localForm && SwapOpen(a_localForm)) {
			OpenSwap(a_localForm, false);  // (the next pass with its 3D here restrains it and closes the window: PuppetRules.h HoldsAnew)
		}
	}

	bool AiOffByUs(const RE::Actor* a_actor)
	{
		std::scoped_lock l(g_lock);
		return a_actor && g_aiOff.contains(a_actor->GetFormID());
	}

	std::uint32_t ListId(const RE::TESObjectREFR* a_ref)
	{
		return a_ref ? servermade::ListId(gates::Get().puppetServerMade, a_ref->GetFormID(), CopyFor(a_ref).net) : 0u;
	}

	std::uint32_t ActId(const RE::TESObjectREFR* a_ref, bool a_gate)
	{
		return a_ref ? servermade::ActId(a_gate, a_ref->GetFormID(), quests::ToServer(ListId(a_ref))) : 0u;
	}

	bool NamesAlias(std::uint32_t a_serverQuest, std::int32_t a_alias)
	{
		const servermade::AliasName name{ a_serverQuest, a_alias };
		std::scoped_lock            l(g_lock);
		return std::ranges::any_of(g_castNames, [&](const auto& a_c) { return a_c.second == name; });
	}

	RE::Actor* CastBody(std::uint32_t a_storyId)
	{
		if (auto* own = spawns::Lookup(a_storyId)) {
			return own;
		}
		servermade::AliasName name;
		{
			std::scoped_lock l(g_lock);
			const auto       it = g_castNames.find(a_storyId);
			if (it == g_castNames.end() || !gates::Get().adoptAliasHolder) {
				return nullptr;
			}
			name = it->second;
		}
		if (const auto net = quests::HeldAs(name.quest, name.alias)) {
			return spawns::Lookup(net);
		}
		bool  held = false;
		auto* a = quests::AliasHolder(name.quest, name.alias, held);
		return a && !held && !a->IsDeleted() && servermade::Runtime(a->GetFormID()) ? a : nullptr;
	}

	void HoldInCombat(std::uint32_t a_formId)
	{
		std::scoped_lock l(g_lock);
		if (auto it = g_replicas.find(a_formId); it != g_replicas.end()) {
			it->second.combatHeld = NowSeconds();
		}
	}

	bool ServerPlace(std::uint32_t a_formId, std::uint32_t& a_space, float (&a_pos)[3], double& a_age)
	{
		std::scoped_lock l(g_lock);
		const auto it = g_replicas.find(a_formId);
		if (it == g_replicas.end() || it->second.placeAt < 0.0 || !g_server.contains(a_formId)) {
			return false;
		}
		const auto& r = it->second;
		a_space = r.placeSpace;
		a_pos[0] = r.placePos.x, a_pos[1] = r.placePos.y, a_pos[2] = r.placePos.z;
		a_age = NowSeconds() - r.placeAt;
		return true;
	}

	std::size_t ServerPlaces(ServerPlaceRow* a_rows, std::size_t a_cap)
	{
		std::scoped_lock  l(g_lock);
		const double      now = NowSeconds();
		std::size_t       n = 0;
		for (const auto id : g_server) {  // (a std::set: form-id order, the same rows each pass)
			const auto it = g_replicas.find(id);
			if (it == g_replicas.end() || it->second.placeAt < 0.0 || it->second.placeSpace == 0) {
				continue;
			}
			if (n < a_cap && a_rows) {
				const auto& r = it->second;
				auto&       o = a_rows[n];
				o.formId = id, o.space = r.placeSpace, o.age = now - r.placeAt;
				o.pos[0] = r.placePos.x, o.pos[1] = r.placePos.y, o.pos[2] = r.placePos.z;
			}
			++n;
		}
		return n;
	}

	bool RideOwn() { return g_rideOwn.load(); }

	bool RideOf(std::uint32_t a_cart, RideView& a_out)
	{
		std::scoped_lock l(g_lock);
		for (const auto& [horseId, h] : g_hitches) {
			if (h.cart != a_cart) {
				continue;
			}
			a_out = RideView{};
			a_out.horse = horseId, a_out.cart = h.cart, a_out.hitch = { h.x, h.y, h.z }, a_out.dyaw = h.dyaw;
			if (const auto it = g_replicas.find(horseId); it != g_replicas.end() && !it->second.buf.Empty() && g_server.contains(horseId)) {
				const double now = NowSeconds();
				const auto   s = it->second.buf.Sample(BufNow(it->second, now));
				a_out.server = true;
				a_out.horsePose = { { s.pose.rootPos.x, s.pose.rootPos.y, s.pose.rootPos.z }, s.pose.rootYaw };
				a_out.age = now - it->second.lastRecv;
			}
			return true;
		}
		return false;
	}

	bool RideSeatOf(std::uint16_t a_player, RideSeatView& a_out)
	{
		a_out = RideSeatView{};
		if (a_player == 0 || !statepipe::LedgerLive()) {
			return false;  // (no id yet; or the ledger held here is an old connection's: nobody is seated by it)
		}
		const std::int32_t fact = statepipe::LedgerValue(sk::net::state::Cls::kRide, rideseat::Subject(a_player));
		{
			std::scoped_lock l(g_lock);
			const auto*      row = rideseat::RowOf(g_rideSeats, fact);
			if (!row) {
				return false;
			}
			a_out.slot = rideseat::Slot(fact);
			a_out.row = *row;
		}
		if (!RideOf(a_out.row.cart, a_out.ride)) {  // (takes g_lock itself)
			return false;
		}
		if (a_out.ride.server) {
			a_out.cartPose = rideseat::Cart(a_out.ride.horsePose, a_out.ride.hitch, a_out.ride.dyaw);
			a_out.pose = rideseat::Seat(a_out.cartPose, a_out.row.at, a_out.row.faceDeg);
		}
		return true;
	}

	bool ForTalk(std::uint32_t a_formId, RE::Actor* a_actor)
	{
		std::scoped_lock l(g_lock);
		auto it = g_replicas.find(a_formId);
		if (it == g_replicas.end() || !a_actor) {
			return false;
		}
		it->second.talkHeld = NowSeconds();
		it->second.holdingSince = 0.0;
		a_actor->NotifyAnimationGraph("IdleForceDefaultState");  // (out of the half-taken seat: standing, which the engine talks to)
		// and its sit state with it: the graph's reset alone left Orgnar in sit state 1 (batch-1117-0543 Freya: still 1 after 3 s, the
		// conversation opened anyway, no menu). A puppet's pose is the server's: the seat is taken again after the conversation (Update)
		if (auto* ast = a_actor->AsActorState(); ast && !puppet::TalkableSitState(static_cast<int>(ast->GetSitSleepState()))) {
			ast->actorState1.sitSleepState = RE::SIT_SLEEP_STATE::kNormal;
		}
		return true;
	}

	void HoldForTalk(std::uint32_t a_formId)
	{
		std::scoped_lock l(g_lock);
		if (auto it = g_replicas.find(a_formId); it != g_replicas.end()) {
			it->second.talkHeld = NowSeconds();
		}
	}

	void FreeToFight(std::uint32_t a_formId, RE::Actor* a_actor)
	{
		std::scoped_lock l(g_lock);
		auto it = g_replicas.find(a_formId);
		if (it == g_replicas.end() || !a_actor || !it->second.restrained) {
			return;
		}
		replica::Unrestrain(a_actor, "free to fight");
		it->second.restrainAt = NowSeconds() + kFightWindow;  // (restrained again by Update, as after a seat's activation)
		it->second.combatHeld = NowSeconds();
	}

	bool StartFight(std::uint32_t a_formId, RE::Actor* a_actor, RE::Actor* a_target)
	{
		if (!a_actor || !a_target) {
			return false;
		}
		if (puppet::LiftRule(gates::Get().fightLiftInCall) == puppet::Lift::kWindow) {
			FreeToFight(a_formId, a_actor);  // (FightLiftInCall=0: unrestrained for kFightWindow)
			return a_actor->StartCombat(a_target);
		}
		{
			std::scoped_lock l(g_lock);
			if (auto it = g_replicas.find(a_formId); it != g_replicas.end()) {
				it->second.combatHeld = NowSeconds();
			}
		}
		// (StartCombat +0x62E020 tests the restraint at its entry only and makes the controller before it returns: docs/re/AI.md 26)
		bool lifted = false, took = false;
		{
			replica::InCallLift lift(a_actor, "a fight's start");
			lifted = lift.Lifted();
			took = a_actor->StartCombat(a_target);
		}
		static std::atomic<std::uint32_t> s_logged{ 0 };
		if (s_logged.fetch_add(1, std::memory_order_relaxed) < 400) {  // (the gym keeps `npcs: the server` lines: the probe puppet-lift-fight reads this one)
			const auto* st = a_actor->AsActorState();
			logger::info("npcs: the server's fight of {:08X} '{}' with {:08X} started here in the engine call ({}, restraint {}; life state {} after it): never left to this game's combat AI (FightLiftInCall)",
				a_formId, a_actor->GetName(), a_target->GetFormID(), took ? "taken" : "refused by the engine", lifted ? "off for the call" : "not ours to lift",
				st ? static_cast<int>(st->GetLifeState()) : -1);
		}
		return took;
	}

	void LogCorpse(std::uint32_t a_formId, const char* a_why)
	{
		auto* a = spawns::Body(a_formId);
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!a || !player) {
			logger::info("npcs: corpse {:08X} ({}): no such actor here", a_formId, a_why);
			return;
		}
		const auto* st = a->AsActorState();
		auto        furn = a->GetOccupiedFurniture().get();
		auto*       root = a->Get3D();
		const auto  rp = root ? root->world.translate : RE::NiPoint3{};
		const auto  p = a->GetPosition();
		logger::info("npcs: corpse {:08X} '{}' ({}): dead {} life {} ragdoll {} cc {} 3d {} root ({:.0f},{:.0f},{:.0f}) pos ({:.0f},{:.0f},{:.0f}) col {} "
		             "furn {:08X} formflags {:08X} disabled {} dist {:.0f}",
			a_formId, a->GetName(), a_why, a->IsDead(), st ? static_cast<int>(st->GetLifeState()) : -1, a->IsInRagdollState(), a->GetCharController() != nullptr,
			a->Is3DLoaded(), rp.x, rp.y, rp.z, p.x, p.y, p.z, root && root->GetCollisionObject() != nullptr, furn ? furn->GetFormID() : 0u, a->GetFormFlags(),
			a->IsDisabled(), p.GetDistance(player->GetPosition()));
	}

	bool FurnitureFact(std::uint32_t a_formId, std::uint32_t a_furniture)
	{
		std::scoped_lock l(g_lock);
		const auto it = g_replicas.find(a_formId);
		if (it == g_replicas.end()) {
			return false;
		}
		it->second.fieldFurn = a_furniture;
		// (round 463, PuppetSeatHeld, productionized by r760) the fact carries no tick: held from its arrival like a change with no server
		// tick; one equal to the applied furniture drops nothing (the stream's field, every batch, says whether a held change was reversed).
		// Its off path, the fact's furniture applied at once, is gone.
		const double now = NowSeconds();
		auto&        r = it->second;
		if (a_furniture != r.furniture && !(r.seatPending && r.seatPendFurn == a_furniture)) {
			HoldSeat(r, a_formId, a_furniture, 0, false, now, "the furn fact");
		}
		return true;
	}

	void OnNewSession()
	{
		if (!gates::Get().newServerNewWorld) {
			return;
		}
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		if (!g_named.empty()) {
			logger::info("npcs: a new session: {} created character(s) named by the server before are forgotten (NewServerNewWorld)", g_named.size());
		}
		for (const auto& [id, n] : g_named) {
			if (n.holder) {
				g_ourHolds.insert(n.holder);  // (as AdoptHolders does for one no longer named)
			}
		}
		// (its numbers are its own: FD000050 of one run is another character in the next)
		g_named.clear();
		g_castNames.clear();
		if (gates::Get().ownMadeServerWord && gates::Get().ownMadeAwaitsWord) {
			for (auto& [f, w] : g_ownAway) {
				w.awaiting = true, w.asked = -1.0, w.askNext = 0.0;  // (r1060: put away by the last server's word: judged by this one's)
			}
		}
		std::erase_if(g_replicas, [](const auto& kv) { return servermade::Made(kv.first); });
		std::erase_if(g_server, [](std::uint32_t f) { return servermade::Made(f); });
		g_adoptNext = 0.0;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns == "shieldkin.npc" && a_event.name == "server") {
			// the NPCs the server simulates: puppets here from this frame, whatever the gates (the whole list each time)
			const double       now = NowSeconds();
			std::scoped_lock   l(g_lock);
			PublishOnExit      pub;
			std::istringstream in(a_event.payload);
			std::string        t;
			g_server.clear();
			for (auto& [id, n] : g_named) {
				n.leftAt = n.listed ? now : n.leftAt;
				n.listed = false;
			}
			g_adoptNext = 0.0;
			std::map<std::uint32_t, float> scales;
			while (in >> t) {
				const auto  w = words::ParseListed(t);
				const auto  f = w.form;
				const auto& name = w.name;
				if (!unresolved::WholeListed(t)) {
					unresolved::Note("npc server", f, unresolved::Kind::kCannot, std::format("token not read to its end: '{}'", t.substr(0, 60)));
				}
				if (w.scale > 0.0f) {
					scales[f] = w.scale;  // (FORM:S: the server's reference scale; main.rs puppets_tokens)
				}
				if (name.alias >= 0 && gates::Get().adoptAliasHolder) {
					auto& n = g_named[f];  // (r1014: FORM@QUEST.ALIAS)
					if (n.name != name) {
						n = Named{ .name = name };  // (a restarted server's numbers are its own)
					}
					n.listed = true;
					g_castNames[f] = name;  // (r1023)
				}
				g_server.insert(f);
				auto& r = g_replicas[f];
				r.lastRecv = (std::max)(r.lastRecv, now);  // (parenthesised: windows.h min/max macros)
				r.firstRecv = (std::min)(r.firstRecv == 0.0 ? now : r.firstRecv, now - kSettle);
				g_lostNow.push_back(f);
			}
			for (const auto& [f, sc] : g_scaleWant) {
				if (!scales.contains(f)) {
					g_scaleTried[f] = 0.0;  // (no longer scaled by the server: its own scale put back, ApplyScales)
				}
			}
			for (const auto& [f, sc] : scales) {
				if (auto w = g_scaleWant.find(f); w == g_scaleWant.end() || w->second != sc) {
					g_scaleTried[f] = 0.0;
				}
			}
			g_scaleWant = std::move(scales);
			{
				std::scoped_lock k(g_keepLock);
				g_keepWant.clear();
				for (const auto& [f, sc] : g_scaleWant) {
					g_keepWant[f] = static_cast<std::uint16_t>(std::lround(sc * 100.0f));
				}
			}
			logger::info("npcs: the server simulates {} NPC(s): {}", g_server.size(), a_event.payload);
			return;
		}
		if (a_event.ns == "shieldkin.npc" && a_event.name == "place") {
			// (UnloadedAtServer; the server, main.rs tick_away_places) `FORM:SPACE:X:Y:Z ...`: where the server has its own NPCs that are in
			// another space than our player (no batch comes here for them). A stream, latest wins, every 2 s.
			const double       now = NowSeconds();
			std::scoped_lock   l(g_lock);
			std::istringstream in(a_event.payload);
			std::string        t;
			while (in >> t) {
				const auto p = words::ParsePlace(t);
				if (!p) {
					unresolved::Payload("npc place", t);
					continue;
				}
				if (!g_server.contains(p->form)) {
					unresolved::Note("npc place", p->form, unresolved::Kind::kNotHereYet, "not in the server's list here; told again every 2 s");
					continue;
				}
				auto& r = g_replicas[p->form];
				r.placeSpace = p->space, r.placePos = { p->x, p->y, p->z }, r.placeAt = now;
			}
			return;
		}
		if (a_event.ns == "shieldkin.npc" && a_event.name == "fly") {
			// (round 303) `<FORM> <state> [<x> <y> <z>]`: the server flies this dragon (state 0 ground, 2 cruising, 3 hovering, 4 landing);
			// `<FORM> -1`: it no longer does. Kept whatever the gate (applied in Update only with [Experimental] FlyState)
			const auto w = words::ParseFly(a_event.payload);
			if (!w) {
				unresolved::Payload("npc fly", a_event.payload);
				return;
			}
			const auto       form = w->form;
			const int        state = w->state;
			std::scoped_lock l(g_lock);
			auto             it = g_fly.find(form);
			if (state < 0) {
				if (it != g_fly.end()) {
					g_fly.erase(it);
					std::scoped_lock fl(g_flyFormsLock);
					g_flyForms.erase(form);
					logger::info("npcs: the server no longer flies {:08X} (FlyState)", form);
				}
				return;
			}
			if (it == g_fly.end() || it->second.state != state) {
				logger::info("npcs: the server flies {:08X}: flight state {} ({})", form, state, a_event.payload);
			}
			g_fly[form] = FlyLine{ state, NowSeconds() };
			{
				std::scoped_lock fl(g_flyFormsLock);
				g_flyForms.insert(form);
			}
			return;
		}
		if (a_event.ns == "shieldkin.ride" && a_event.name == "hitch") {
			// `<cart> <horse> <x> <y> <z> <dyaw>;...` (the whole list; empty: the ride is over, the carts are the engine's again)
			std::scoped_lock   l(g_lock);
			std::istringstream in(a_event.payload);
			std::string        item;
			g_hitches.clear();
			while (std::getline(in, item, ';')) {
				if (const auto r = words::ParseRideRow(item)) {
					Hitch t;
					t.cart = r->first, t.x = r->x, t.y = r->y, t.z = r->z, t.dyaw = r->angle;
					g_hitches[r->second] = t;
				} else {
					unresolved::Payload("ride hitch", item);
				}
			}
			logger::info("ride: {} cart(s) on the server's horses: {}", g_hitches.size(), a_event.payload.empty() ? "(the ride is over)" : a_event.payload);
			return;
		}
		if (a_event.ns == "shieldkin.ride" && a_event.name == "riders") {
			// (r850) `<rider> <cart or horse> <x> <y> <z> <facing in degrees>;...` (the whole list; empty: the ride is over)
			std::scoped_lock   l(g_lock);
			std::istringstream in(a_event.payload);
			std::string        item;
			g_riders.clear();
			while (std::getline(in, item, ';')) {
				if (const auto r = words::ParseRideRow(item)) {
					RiderSeat t;
					t.on = r->second, t.at.x = r->x, t.at.y = r->y, t.at.z = r->z, t.faceDeg = r->angle;
					g_riders[r->first] = t;
				} else {
					unresolved::Payload("ride riders", item);
				}
			}
			logger::info("ride: {} rider(s) in the server's seats: {}", g_riders.size(), a_event.payload.empty() ? "(the ride is over)" : a_event.payload);
			return;
		}
		if (a_event.ns == "shieldkin.ride" && a_event.name == "own") {
			// (r860) "1" while the players ride apart on carts of their own; "" at the fold and when the ride ends
			const bool own = rideseat::OwnOn(a_event.payload);
			if (g_rideOwn.exchange(own) != own) {
				logger::info("ride: {}", own ? "own carts: each player rides its own copy of the opening, the other players hidden" : "the carts are one ride now (the fold): the other players shown");
			}
			return;
		}
		if (a_event.ns == "shieldkin.ride" && a_event.name == "seats") {
			// `<slot> <cart> <x> <y> <z> <yaw>;...` (the whole table; empty: the ride is over). Kept whatever the switch says; read under it.
			std::scoped_lock l(g_lock);
			const int        n = rideseat::ParseSeats(a_event.payload, g_rideSeats);
			if (const auto rows = std::ranges::count(a_event.payload, ';') + (a_event.payload.empty() || a_event.payload.back() == ';' ? 0 : 1); n < rows) {
				unresolved::Payload("ride seats", a_event.payload);
			}
			logger::info("ride: {} seat row(s) from the server: {}", n, a_event.payload.empty() ? "(the ride is over)" : a_event.payload);
			return;
		}
		// (r882) `shieldkin.npc lost` (the owner hand-over, [Experimental] NpcPuppet + --npc-puppet) is retired: no game owns an NPC
	}

	void OnOwned(const std::vector<std::uint32_t>& a_formIds)
	{
		std::scoped_lock l(g_lock);
		if (!puppet::MayReleaseToLocalAi(gates::Get().noLocalAi, true)) {
			logger::error("no-local-ai: the server said we own {} NPC(s): refused, they stay held (a server bug, norun.rs)", a_formIds.size());
			return;
		}
		for (auto id : a_formIds) {
			if (auto it = g_replicas.find(id); it != g_replicas.end()) {
				it->second.lastRecv = 0.0;  // next Update releases it to local AI (we are the authority)
			}
		}
	}

	namespace
	{
		// (g_lock held) every game shows a server-driven NPC at the server's reference scale (g_scaleWant); one it no longer scales goes
		// back to the scale it had before. The engine's own SetScale (TESObjectREFR::SetScale, se19239: refScale and the 3D), tried at most
		// once a second while this game's refScale or 3D root differs.
		void ApplyScales(double a_now)
		{
			for (auto it = g_scaleTried.begin(); it != g_scaleTried.end();) {
				const auto f = it->first;
				auto*      a = spawns::Body(f);
				const auto w = g_scaleWant.find(f);
				if (!a) {
					++it;
					continue;
				}
				auto& rt = a->GetReferenceRuntimeData();
				if (w == g_scaleWant.end()) {
					// the server's list no longer scales it: its own scale back (once), then forgotten
					if (auto o = g_scaleOrig.find(f); o != g_scaleOrig.end()) {
						if (rt.refScale != o->second) {
							a->SetScale(static_cast<float>(o->second) / 100.0f);
							logger::info("npcs: the server no longer scales {:08X}: back to its own scale {:.2f}", f, o->second / 100.0f);
						}
						g_scaleOrig.erase(o);
					}
					it = g_scaleTried.erase(it);
					continue;
				}
				if (!a->Is3DLoaded()) {
					++it;
					continue;
				}
				const float want = w->second;
				const auto  want16 = static_cast<std::uint16_t>(std::lround(want * 100.0f));
				const auto* root = a->Get3D();
				// (the 3D root carries the race's and NPC's heights too: GetScale() is refScale x those, and must match the root)
				const bool  rootOff = root && std::fabs(root->world.scale - a->GetScale()) > 0.01f * a->GetScale();
				// (down: the server's ragdoll has the body, or the engine has it down or getting up: round 13's 2df78c58 rule, kept)
				const auto* ks = a->AsActorState();
				const bool  owned = brawl::bodies::Owns(f) || a->IsInRagdollState() || (ks && static_cast<int>(ks->GetKnockState()) != 0);
				{
					// (every change of this game's refScale or root under a server scale, with the knock state: a run names the moment
					// something else writes them; ragdoll.md round 14)
					auto&       seen = g_scaleSeen[f];
					const float rootNow = root ? root->local.scale : 0.0f;
					if (seen.first != rt.refScale || std::fabs(seen.second - rootNow) > 0.005f) {
						static int watched = 0;
						if (seen.first != 0 && ++watched <= 60) {
							const auto* as = a->AsActorState();
							logger::info("npcs: scale watch {:08X}: refScale {:.2f} -> {:.2f}, root local {:.3f} -> {:.3f} (world {:.3f}); knock state {}, the server's ragdoll or the engine has him down {}",
								f, seen.first / 100.0f, rt.refScale / 100.0f, seen.second, rootNow, root ? root->world.scale : 0.0f,
								as ? static_cast<int>(as->GetKnockState()) : -1, owned ? "has him" : "does not");
						}
						seen = { rt.refScale, rootNow };
					}
				}
				const auto fix = puppet::ScaleAction(rt.refScale != want16, rootOff, owned, a_now - it->second);
				if (fix == puppet::ScaleFix::kNone) {
					++it;
					continue;
				}
				g_scaleOrig.try_emplace(f, rt.refScale);
				const auto before = rt.refScale;
				const float rootBefore = root ? root->world.scale : 0.0f;
				if (fix == puppet::ScaleFix::kRefScaleOnly) {
					// (under the server's ragdoll: the field only, never the engine's SetScale and its controller/3D rebuild)
					rt.refScale = want16;
					g_scaleSeen[f].first = want16;
					static int fixedLog = 0;
					if (++fixedLog <= 40) {
						logger::info("npcs: the server's scale {:.3f} put back on {:08X} under the server's ragdoll: refScale only (was {:.2f}; actor {:.3f}, 3D root {:.3f})",
							want, f, before / 100.0f, a->GetScale(), rootBefore);
					}
					++it;
					continue;
				}
				a->SetScale(want);
				it->second = a_now;
				if (root) {
					g_scaleSeen[f] = { rt.refScale, root->local.scale };
				}
				static int logged = 0;
				if (++logged <= 40) {
					logger::info("npcs: the server's scale {:.3f} set on {:08X} (refScale here was {:.2f}, actor {:.3f}, 3D root {:.3f})", want, f, before / 100.0f,
						a->GetScale(), rootBefore);
				}
				++it;
			}
		}
	}

	namespace
	{
		std::atomic<std::uint64_t> g_driveFrames{ 0 };
	}

	std::uint64_t DriveFrames() { return g_driveFrames.load(std::memory_order_relaxed); }

	void KeepServerScale(RE::Actor* a_actor)
	{
		if (!a_actor) {
			return;
		}
		std::uint16_t want = 0;
		{
			std::scoped_lock k(g_keepLock);
			const auto       it = g_keepWant.find(a_actor->GetFormID());
			if (it == g_keepWant.end()) {
				return;
			}
			want = it->second;
		}
		auto& rt = a_actor->GetReferenceRuntimeData();
		if (rt.refScale != want) {
			static int said = 0;
			if (++said <= 40) {
				const auto* as = a_actor->AsActorState();
				logger::info("npcs: the server's scale {:.2f} put back on {:08X} in the body's own frame (refScale here was {:.2f}; knock state {})", want / 100.0f,
					a_actor->GetFormID(), rt.refScale / 100.0f, as ? static_cast<int>(as->GetKnockState()) : -1);
			}
			rt.refScale = want;  // (the field only: never the engine's SetScale under a ragdoll, PuppetRules.h ScaleAction)
		}
		// (batch-1123-1819 host: the engine lerps the 3D root's local scale down ~0.01 a frame, 1.287 -> 1.009, standing or down; under
		// the ragdoll nothing set it again. The root is held at the actor's scale, refScale x its heights, as SetScale leaves it)
		if (auto* root = a_actor->Get3D()) {
			const float wantRoot = a_actor->GetScale();
			// The lerp is the engine's own root-scale controller (decompiled, docs/re/RAGDOLL.md "4. Scaled actors"): at the knock
			// (+0x685420, knock state 2 or 6) the engine calls +0x5DE7E0(actor, 1.0), which finds or makes a time controller on the
			// 3D root (vtable +0x16D69E8; +0x48 the start scale, the root's at that moment, +0x4C the target, +0x1C/+0x50 now and
			// now + 0.5 s) that writes the root's local scale from start to target every frame: so writing the node is undone the
			// next frame. The get-up (knock state 0, +0x6878D0) starts it again toward the scale it kept. Its start and target are
			// held at the server's scale, so the controller writes ours.
			// (the vtable is SkyrimVR 1.4.15's: on SE/AE it would match some other object; docs/design/flat-players.md)
			const bool vr = REL::Module::IsVR();
			static const REL::Relocation<std::uintptr_t> scaleCtlVtbl{ REL::Offset(0x16D69E8) };
			for (auto* c = vr ? root->GetControllers() : nullptr; c; c = c->next.get()) {
				if (*reinterpret_cast<std::uintptr_t*>(c) != scaleCtlVtbl.address()) {
					continue;
				}
				auto* from = reinterpret_cast<float*>(reinterpret_cast<std::uintptr_t>(c) + 0x48);
				auto* to = reinterpret_cast<float*>(reinterpret_cast<std::uintptr_t>(c) + 0x4C);
				if (std::fabs(*to - wantRoot) > 0.005f * wantRoot || std::fabs(*from - wantRoot) > 0.005f * wantRoot) {
					static int ctlSaid = 0;
					if (++ctlSaid <= 20) {
						const auto* as = a_actor->AsActorState();
						logger::info("npcs: {:08X}'s root-scale controller retargeted to the server's scale (it lerped {:.3f} -> {:.3f}; now {:.3f}; knock state {})",
							a_actor->GetFormID(), *from, *to, wantRoot, as ? static_cast<int>(as->GetKnockState()) : -1);
					}
					*from = wantRoot;
					*to = wantRoot;
				}
			}
			if (std::fabs(root->local.scale - wantRoot) > 0.005f * wantRoot) {
				static int rootSaid = 0;
				if (++rootSaid <= 20) {
					logger::info("npcs: {:08X}'s 3D root held at the server's scale in the body's own frame ({:.3f} -> {:.3f})", a_actor->GetFormID(), root->local.scale, wantRoot);
				}
				root->local.scale = wantRoot;
			}
		}
	}

	// ---- (r940, [Experimental] RefusedDeathPutBack; PuppetRules.h RefusedDeathRule; hardening-exit.md 1.1) a refused death is put back ------
	namespace
	{
		struct Refused
		{
			double since{};
			double grace{};
			bool   saidWait{};
		};
		constexpr std::size_t             kRefusedCap = 512;
		std::mutex                        g_refusedLock;  // a leaf: never held around an engine call or another module's
		std::map<std::uint32_t, Refused> g_refused;      // wire id -> the server has it alive, this game has it dead
		std::set<std::uint32_t>           g_unraised;     // ... the engine would not raise: not asked again in this run of the server

		std::map<std::uint32_t, double>   g_killedAt;     // (r967) wire id -> when the server's `killed` of it came (under g_refusedLock)

		// (r967, PuppetRules.h OwnEnginesDeath) this engine's own kill of the server's NPC, the server having it alive
		bool OwnDeath(std::uint32_t a_form, const RE::Actor* a_actor, std::uint8_t a_flags, bool a_servers, double a_now)
		{
			if (!a_servers || !a_actor->IsDead() || (a_flags & sk::net::kNpcDead)) {
				return false;
			}
			const auto wire = sk::net::IsNetId(a_form) ? a_form : quests::ToServer(a_form);
			double     since = -1.0;
			{
				std::scoped_lock l(g_refusedLock);
				if (const auto k = g_killedAt.find(wire); k != g_killedAt.end()) {
					since = a_now - k->second;
				}
			}
			return puppet::OwnEnginesDeath(gates::Get().deathWordKnown, true, true, false, statepipe::LedgerValue(sk::net::state::Cls::kDeath, wire) > 0, since);
		}

		void NoteRefused(std::uint32_t a_wire, double a_now, double a_grace)
		{
			std::scoped_lock l(g_refusedLock);
			if (a_wire != 0 && !g_unraised.contains(a_wire) && (g_refused.size() < kRefusedCap || g_refused.contains(a_wire))) {
				g_refused.try_emplace(a_wire, Refused{ a_now, a_grace, false });
			}
		}

		// (g_lock held, game thread) The engine's own way back: Actor::Resurrect (VR +0x5DD850, SE 36331; vfunc 0xAD in VR, 0xAB on flat, called
		// through the vtable, so no headset is assumed). Read from the decompile (12-21): it clears the actor's life, knock and sit states
		// (+0x645920), restores its health to its maximum, takes it out of the process lists' dead, rebuilds the severed limbs, gives it a
		// process if it has none and sets its 3D's motion back; with a_resetInventory it also resets the inventory (not wanted: the body's
		// things are the server's). It returns at once for an actor placed dead (+0x29B330: ACHR flag 0x200), which the rule never asks for.
		void PutBackOne(std::uint32_t a_wire, RE::Actor* a_actor, Replica* a_r, double a_now)
		{
			HoldAcrossSwap(a_actor, "put back alive");  // (r1034: the Resurrect writes life state 0; closed by this frame's pass)
			a_actor->Resurrect(false, true);
			if (a_actor->IsDead()) {
				logger::warn("npcs: {:08X} '{}' not put back: the engine's Resurrect left it dead", a_wire, a_actor->GetName());
				std::scoped_lock l(g_refusedLock);
				if (g_unraised.size() < kRefusedCap) {
					g_unraised.insert(a_wire);
				}
				return;
			}
			// no frame of this game's AI: restrained and given DoNothing before the engine updates it again
			HoldStill(a_actor, true);
			const char* where = "where it stood";
			if (a_r) {
				a_r->restrained = true;
				TakeFresh(a_wire, servermade::HeldBy::kPutBack);
				a_r->flags &= static_cast<std::uint8_t>(~sk::net::kNpcDead);
				a_r->deadAt = 0.0, a_r->corpseLogged = false, a_r->localDeathLogged = false;
				a_r->drawn = false, a_r->lastFlags = 0, a_r->bodyOwned = false, a_r->hasWrote = false, a_r->flyShown = -1, a_r->flyEngine = -1;  // (its engine state starts over)
				a_r->furnitureTried = 0.0, a_r->holdingSince = 0.0;
				const auto here = replica::SpaceOf(a_actor);
				if (!a_r->buf.Empty() && a_r->space == here) {
					const auto p = a_r->buf.Sample(BufNow(*a_r, a_now)).pose;
					a_actor->SetPosition(RE::NiPoint3{ p.rootPos.x, p.rootPos.y, p.rootPos.z }, true);
					a_actor->SetAngle(RE::NiPoint3{ a_actor->GetAngleX(), a_actor->GetAngleY(), p.rootYaw });
					where = "at the server's place (its stream)";
				} else if (a_r->placeAt >= 0.0 && a_r->placeSpace == here) {
					a_actor->SetPosition(RE::NiPoint3{ a_r->placePos.x, a_r->placePos.y, a_r->placePos.z }, true);
					where = "at the server's place";
				}
			}
			harm::ShowHealthAgain(a_wire);
			deathrelay::Alive(a_wire);
			const auto* st = a_actor->AsActorState();
			logger::info("npcs: {:08X} put back alive: the server refused its death here ('{}', {}; life state {}, {})", a_wire, a_actor->GetName(), where,
				st ? static_cast<int>(st->GetLifeState()) : -1, a_r ? "the server's puppet again" : "held until the server names it");
		}

		void PutBackRefused(double a_now)  // (g_lock held, game thread)
		{
			if (!gates::Get().refusedDeathPutBack) {
				return;
			}
			std::map<std::uint32_t, Refused> waiting;
			{
				std::scoped_lock l(g_refusedLock);
				if (g_refused.empty()) {
					return;
				}
				waiting = g_refused;
			}
			for (const auto& [wire, w] : waiting) {
				const auto local = sk::net::IsNetId(wire) ? wire : quests::ToLocal(wire);
				auto*      a = spawns::Body(wire);
				if (!a) {
					continue;  // (not in memory: judged when it is; a new run of the server forgets it)
				}
				const auto it = g_replicas.find(local);
				auto*      r = it != g_replicas.end() ? &it->second : nullptr;
				puppet::RefusedDeath d;
				d.deadHere = a->IsDead();
				d.startsDead = (a->GetFormFlags() & RE::Actor::RecordFlags::kStartsDead) != 0;
				d.loaded = a->Is3DLoaded() && !a->IsDisabled() && !a->IsDeleted();
				d.bodyStream = brawl::bodies::Owns(a->GetFormID());
				d.streamDead = r && (r->flags & sk::net::kNpcDead) != 0;
				d.ledgerLive = statepipe::LedgerLive();
				d.ledgerDead = statepipe::LedgerValue(sk::net::state::Cls::kDeath, wire) > 0;
				d.since = a_now - w.since, d.grace = w.grace;
				const auto what = puppet::RefusedDeathRule(true, d);
				if (what == puppet::PutBack::kWait) {
					if (!w.saidWait && d.deadHere && d.since > 5.0) {
						logger::info("npcs: {:08X} dead here, alive on the server: its put-back waits (loaded {}, the body stream holds it {}, the ledger is here {})", wire,
							d.loaded, d.bodyStream, d.ledgerLive);
						std::scoped_lock l(g_refusedLock);
						if (auto q = g_refused.find(wire); q != g_refused.end()) {
							q->second.saidWait = true;
						}
					}
					continue;
				}
				{
					std::scoped_lock l(g_refusedLock);
					g_refused.erase(wire);
				}
				if (what == puppet::PutBack::kNow) {
					PutBackOne(wire, a, r, a_now);
				}
			}
		}
	}

	void ServerKilled(std::uint32_t a_wire)
	{
		const auto now = NowSeconds();
		std::scoped_lock l(g_refusedLock);
		std::erase_if(g_killedAt, [&](const auto& k) { return now - k.second > puppet::kLocalDeathGrace; });
		g_killedAt[a_wire] = now;
	}

	void DeathRefused(std::uint32_t a_wire) { NoteRefused(a_wire, NowSeconds(), puppet::kRefusedGrace); }

	void ForgetRefusedDeaths()
	{
		std::scoped_lock l(g_refusedLock);
		g_refused.clear();
		g_unraised.clear();
	}

	void Update()
	{
		const double     now = NowSeconds();
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		g_driveFrames.fetch_add(1, std::memory_order_relaxed);
		ApplyScales(now);
		if (g_afterLoad.load(std::memory_order_relaxed)) {
			if (g_afterLoadAt < 0.0) {
				g_afterLoadAt = now;
			} else if (now - g_afterLoadAt > kAfterLoadHold) {
				g_afterLoad.store(false, std::memory_order_relaxed);
			}
		}
		TrackSession();
		AdoptHolders(now);  // (r1014: before every look-up below)
		LetGo();
		ReleaseAi(false);  // (r904, AwayNoAi)
		PutBackRefused(now);  // (r940: before the holds and the puppet writes below, which take it from here this same frame)
		HoldUnspoken(now);
		ApplyServerLooks();  // (r921, PuppetLookServer)
		const auto puppet = [](std::uint32_t f) { return g_server.contains(f); };  // (r882: NpcPuppet retired; a server-driven NPC is the puppet)
		{
			for (auto f : g_lostNow) {
				if (!g_server.contains(f)) {
					continue;
				}
				if (auto* a = spawns::Body(f); a && a->Is3DLoaded()) {
					HoldStill(a, true);
					if (auto it = g_replicas.find(f); it != g_replicas.end()) {
						it->second.restrained = true;
						TakeFresh(f, servermade::HeldBy::kList);  // (the stream's pass below finds it restrained and would never take it)
					}
				} else if (auto it = g_replicas.find(f); it != g_replicas.end() && gates::Get().puppetHeldAcrossSwap) {
					it->second.restrained = false;  // (r1034: named while it has no 3D here, so not restrained above: in its first loaded pass)
				}
			}
			std::erase_if(g_lostNow, [](std::uint32_t f) { return g_server.contains(f); });
		}
		std::size_t      driven = 0, unloaded = 0, mounts = 0, settling = 0;
		for (auto it = g_replicas.begin(); it != g_replicas.end();) {
			auto& [formId, r] = *it;
			if (!r.seatAsked && g_server.contains(formId)) {
				// (r1018, FurnHeldUntilNamed) its seat may have been told before the list named it (FurnitureFact found no replica)
				const auto owed = puppetseat::LedgerSeat(gates::Get().furnHeldUntilNamed && statepipe::Owns(sk::net::state::Cls::kFurn), false, true, r.flagsTick != 0,
					statepipe::LedgerValue(sk::net::state::Cls::kFurn, formId));
				r.seatAsked = true;
				if (const auto seat = owed ? quests::ToLocal(owed) : 0u; seat != 0) {
					r.fieldFurn = seat;
					HoldSeat(r, formId, seat, 0, false, now, "the furn fact told before it was named (FurnHeldUntilNamed)");
				}
			}
			ApplyHeldSeat(r, formId, now);  // (PuppetSeatHeld: a held change at its tick, before anything here reads the furniture)
			if (now - r.lastRecv > kReleaseAfter && !g_server.contains(formId)) {  // (a server-driven one waits for its stream: never local AI)
				Release(formId, r);
				it = g_replicas.erase(it);
				continue;
			}
			auto* actor = spawns::Body(formId);
			if (actor && !servermade::Made(formId) && r.body != actor->GetFormID()) {
				if (r.body != 0) {
					// (r1100) another actor shows it now (Corpses.cpp): held and written from its first frame, as AdoptHolders does for another holder
					r.restrained = false, r.hasWrote = false, r.loadedSince = -1.0;
					r.drawn = false, r.lastFlags = 0, r.bodyOwned = false, r.furnitureTried = 0.0, r.holdingSince = 0.0;  // (its engine state starts over, as PutBack's)
					harm::ShowHealthAgain(formId);  // (and the server's health of it is written on this one)
					logger::info("npcs: {:08X} is shown by {:08X} here now, by {:08X} before: the server's from this frame (LivingPlace)", formId, actor->GetFormID(), r.body);
				}
				r.body = actor->GetFormID();
			}
			if ((!actor || !actor->Is3DLoaded()) && unresolved::Due(r.unmetAt, now)) {
				unresolved::Ref(g_server.contains(formId) ? "npc server" : "npc batch", quests::ToServer(formId), unresolved::kAnyActor, "held, driven once it is here", true);
			}
			// An unridden mount runs on our own AI: a horse moved by SetPosition doesn't tow its cart (m6d: the extras'
			// carts never left for Helgen, and Bjorn's horse died in the tether). Its package and scene are the same here.
			RE::NiPointer<RE::Actor> rider;
			// (a server-driven horse, MQ101's ride: never handed to our AI; its cart follows it at the server's hitch, PlaceCarts)
			if (actor && IsHorse(actor) && !actor->GetMountedBy(rider) && !g_server.contains(formId) && puppet::MayReleaseToLocalAi(gates::Get().noLocalAi, true) && tune::Get("npcs.mountsLocal", 1.0f) != 0.0f) {
				Release(formId, r);
				if ((r.flags & sk::net::kNpcDead) && !actor->IsDead()) {
					actor->KillImmediate();
				}
				++mounts;
				++it;
				continue;
			}
			// (NpcEdges) an action start is an event that expires: whatever this frame does with the replica, its edges are consumed now,
			// played below only if still fresh, so an actor that loads, settles or stands up later doesn't swing at nothing.
			const std::uint8_t prevFlags = r.lastFlags;
			if (gates::Get().npcEdges) {
				r.lastFlags = r.flags;
			}
			if (!r.restrained && now - r.firstRecv < kSettle && !gates::Get().noLocalAi) {  // (r847: no settle window on local AI)
				++settling;
				++it;
				continue;
			}
			if (actor) {
				// (AwayHold) when our frames first saw its 3D (PlaceAway's settle)
				if (!actor->Is3DLoaded()) {
					r.loadedSince = -1.0;
				} else if (r.loadedSince < 0.0) {
					r.loadedSince = now;
				}
				WatchCrossed(actor, formId, r, now);  // (r1150)
				// (r1126, AwayTempReady) the grid: its cell attached, our player in one cell
				const auto* in = actor->GetParentCell();
				r.attachedSince = !in || !in->IsAttached() ? -1.0 : r.attachedSince < 0.0 ? now : r.attachedSince;
				const auto* me = RE::PlayerCharacter::GetSingleton();
				const auto* mine = me ? me->GetParentCell() : nullptr;
				if (const auto cell = mine ? mine->GetFormID() : 0u; cell != g_playerCell) {
					g_playerCell = cell, g_playerCellAt = now;
				}
			}
			if (actor && g_server.contains(formId) && !sk::net::IsNetId(formId)) {
				HoldAi(actor, r, now);  // (r904, AwayNoAi: before the moves below, so a moved copy has no AI to bring it back)
			}
			if (actor && !actor->Is3DLoaded() && gates::Get().unloadedAtServer && g_server.contains(formId)) {
				PlaceUnloaded(actor, r, now);
			} else if (actor && actor->Is3DLoaded()) {
				r.unloadedSince = -1.0;
				if (gates::Get().awayAtServer && g_server.contains(formId)) {
					if (PlaceAway(actor, r, now)) {
						++unloaded;  // (moved out of our cells: the stale stream of it is not played on it this frame)
						++it;
						continue;
					}
				}
				// (mq-run round 220, PuppetRules.h AwayStill; [Experimental] AwayStill productionized by r760) left here with the server's place in
				// another space: not this game's AI. Silenced where it stands, once per 3D load (nothing moved: no cross-cell move races its load)
				if (g_server.contains(formId) && r.placeSpace != 0 &&
					puppet::AwayStill(actor->IsDisabled(), r.placeAt < 0.0 ? -1.0 : now - r.placeAt, replica::SpaceOf(actor) != r.placeSpace, now - r.lastRecv,
						now - r.talkHeld < 10.0, actor->IsInCombat(), r.stillLoad == r.loadedSince)) {
					r.stillLoad = r.loadedSince;
					HoldStill(actor, true);
					r.restrained = true;
					TakeFresh(formId, servermade::HeldBy::kAwayStill);
					logger::info("npcs: away copy: {} ({:08X}) loaded here in {:08X}, the server has it in {:08X}: silenced where it stands (AwayStill)", actor->GetName(), formId,
						replica::SpaceOf(actor), r.placeSpace);
				}
			}
			if (actor && !actor->Is3DLoaded() && !r.buf.Empty()) {
				Fetch(actor, r, now);
			}
			if (!actor || !actor->Is3DLoaded() || r.buf.Empty()) {
				++unloaded;
				++it;
				continue;
			}
			// the server's ragdoll drives this actor's body (BrawlBodies: knocked down or a corpse): no pose, furniture or restraint
			// from here until it hands the actor back (the engine's own ragdoll would be fought; a restrained actor can't be
			// knocked down at all), only a death
			if (brawl::bodies::Owns(actor->GetFormID())) {
				r.bodyOwned = true;
				// (round 15, KnockHoldRules.h WarpWeight) the engine's get-up plays here; its place and heading are moved the rest of the
				// way to the server's by the share of the server's get-up time done, so he stands where and as the server says when the
				// hold ends, on every screen (the hand-back's glide and turn had 28-32 units and 40-49 deg to make up, batch-1123-1819).
				// From the engine's knock state 6 on (in 5 it sets the heading from the pose itself, +0x686D80) or 0.
				float       ww = 0.0f;
				const auto* kst = actor->AsActorState();
				const int   kks = kst ? static_cast<int>(kst->GetKnockState()) : -1;
				// (round 18, KnockHoldRules.h FollowsBody) through the ragdoll the reference follows the server's place (the body's), so the
				// engine's set at knock state 5 is a step of a few units, not the 62-346 it jumped from the knock's start
				if (brawl::knock::FollowsBody(kks, actor->IsDead(), true) && !r.buf.Empty()) {
					const auto  sampled = r.buf.Sample(BufNow(r, now));
					const auto  at = actor->GetPosition();
					const float a3[3] = { at.x, at.y, at.z }, t3[3] = { sampled.pose.rootPos.x, sampled.pose.rootPos.y, sampled.pose.rootPos.z };
					float       o3[3];
					if (brawl::knock::FollowStep(a3, t3, o3)) {
						actor->SetPosition(RE::NiPoint3{ o3[0], o3[1], o3[2] }, false);
						++r.followFrames;
					} else if (r.followFrames >= 0) {
						logger::info("npcs: {} ({:08X}) the server's place {:.0f} units from the reference in one frame through the ragdoll: not followed", actor->GetName(), formId,
							std::sqrt((t3[0] - a3[0]) * (t3[0] - a3[0]) + (t3[1] - a3[1]) * (t3[1] - a3[1])));
					}
				} else if (r.followFrames > 0) {
					logger::info("npcs: {} ({:08X}) the reference followed the body {} frames through the ragdoll (knock state now {})", actor->GetName(), formId, r.followFrames, kks);
					r.followFrames = 0;
				}
				// (round 17, KnockHoldRules.h DropShare) the height comes down to the server's place as a fall, from knock state 5: the
				// engine lays its clip at the place its ragdoll left (a body bent over the fire pit's rim got up flat at rim height)
				if (gates::Get().getupGlide && !actor->IsDead() && brawl::bodies::GetUpWarp(formId, nullptr) && (brawl::knock::GettingUp(kks) || kks == brawl::knock::kNormal) && !r.buf.Empty()) {
					const auto sampled = r.buf.Sample(BufNow(r, now));
					const auto at = actor->GetPosition();
					if (r.dropGap < -0.5f) {
						r.dropGap = at.z - sampled.pose.rootPos.z, r.dropAt = now, r.dropPrev = 0.0f;
						if (r.dropGap > brawl::knock::kDropMin) {
							logger::info("npcs: {} ({:08X}) the engine's get-up began {:.1f} units over the server's place: brought down to it as a fall ({:.2f} s)", actor->GetName(), formId, r.dropGap,
								std::sqrt(2.0 * r.dropGap / brawl::knock::kGravityU));
						}
					} else if (r.dropGap > brawl::knock::kDropMin && r.dropPrev < 1.0f) {
						const float share = brawl::knock::DropShare(r.dropGap, now - r.dropAt), f = brawl::knock::WarpStep(r.dropPrev, share);
						if (f > 0.0f) {
							actor->SetPosition(RE::NiPoint3{ at.x, at.y, at.z + (sampled.pose.rootPos.z - at.z) * f }, true);
						}
						r.dropPrev = share;
					}
				} else if (!brawl::bodies::GetUpWarp(formId, nullptr)) {
					r.dropGap = -1.0f;
				}
				if (gates::Get().getupGlide && !actor->IsDead() && brawl::bodies::GetUpWarp(formId, &ww) && (kks == brawl::knock::kGetUp || kks == brawl::knock::kNormal) && !r.buf.Empty()) {
					const auto sampled = r.buf.Sample(BufNow(r, now));
					const auto at = actor->GetPosition();
					const float yaw = actor->GetAngleZ();
					if (r.warpPrev < 0.0f) {
						r.warpPrev = ww;  // (a late start closes the whole gap over what is left of the window)
						r.warpGap = std::sqrt((at.x - sampled.pose.rootPos.x) * (at.x - sampled.pose.rootPos.x) + (at.y - sampled.pose.rootPos.y) * (at.y - sampled.pose.rootPos.y));
						r.warpTurn = std::fabs(brawl::knock::TurnToward(0.0f, sampled.pose.rootYaw - yaw, 1.0f));
						r.warpTurn = (r.warpTurn > 3.14159265f ? 6.2831853f - r.warpTurn : r.warpTurn) * 57.29578f;
						logger::info("npcs: {} ({:08X}) the engine's get-up began here {:.1f} units and {:.0f} deg from the server's place and heading ({:.0f}% of the server's get-up done): moved there over the rest of it",
							actor->GetName(), formId, r.warpGap, r.warpTurn, ww * 100.0f);
					} else {
						const float f = brawl::knock::WarpStep(r.warpPrev, ww);
						if (f > 0.0f) {
							actor->SetPosition(RE::NiPoint3{ at.x + (sampled.pose.rootPos.x - at.x) * f, at.y + (sampled.pose.rootPos.y - at.y) * f, at.z }, true);
							actor->SetAngle(RE::NiPoint3{ actor->GetAngleX(), actor->GetAngleY(), brawl::knock::TurnToward(yaw, sampled.pose.rootYaw, f) });
						}
						if (ww >= 1.0f && r.warpPrev < 1.0f) {
							logger::info("npcs: {} ({:08X}) the get-up's place and heading are the server's (from {:.1f} units and {:.0f} deg at its start)", actor->GetName(), formId, r.warpGap, r.warpTurn);
						}
						r.warpPrev = ww;
					}
				} else if (r.warpPrev >= 0.0f && !brawl::bodies::GetUpWarp(formId, nullptr)) {
					r.warpPrev = -1.0f;
				}
				if ((r.flags & sk::net::kNpcDead) && !actor->IsDead()) {
					++g_actions.kills;
					if (!coop::CreditedDeath(actor)) {
						brawl::bodies::KillHere(actor, "the authority, a streamed body");
						coop::FinishFlightDeath(actor, "the server's death");
					}
				}
				++it;
				continue;
			}
			const bool session = g_session.load(std::memory_order_relaxed);
			const bool swapHeld = puppet::HeldAcrossSwap(gates::Get().puppetHeldAcrossSwap, session, SwapOpen(actor->GetFormID()));
			const bool anew = swapHeld && puppet::HoldsAnew(swapHeld, SwapDown(actor->GetFormID()), actor->IsDisabled(), true);
			if (anew) {
				// (r1034) we took it down and stood it up: what the record remembers is of the body before
				const auto* st = actor->AsActorState();
				logger::info("npcs: {:08X} '{}' is back with its 3D after our own swap (life state {}): restrained in this pass, held by the mind guards until now (PuppetHeldAcrossSwap)", formId,
					actor->GetName(), st ? static_cast<int>(st->GetLifeState()) : -1);
				r.restrained = false, r.restrainAt = 0.0;
			}
			if (!r.restrained) {
				// local AI animates but never decides ([Experimental] NpcPuppet: restrained for real, as players' bodies are)
				HoldStill(actor, puppet::FirstHoldRestrains(gates::Get().puppetHeldAcrossSwap, gates::Get().noLocalAi, session, puppet(formId)) || tune::Get("npcs.restrain", 0.0f) != 0.0f);
				r.restrained = true;
				if (anew) {
					CloseSwap(actor->GetFormID());  // (its restraint holds it from here)
				}
				TakeFresh(formId, servermade::HeldBy::kStream);  // (r1010: held by its restraint from here on)
			}
			// (r962) Looked at every frame, seated and fighting too: Parked() below is asked only of one that stands, two seconds after a change
			// of cell, so a package lost in a seat or a fight was seen when he left it, or never.
			if (puppet(formId) && r.restrainAt <= 0.0 && !actor->IsDead()) {
				const auto* life = actor->AsActorState();
				// (r1034, r1036: the guards hold it; one no pass has met is restrained by MeetFirst at this pass's end)
				const bool unmet = puppet::HeldByDefault(gates::Get().puppetHeldFirstFrames, session, gates::Get().noLocalAi, true, WordOn(actor));
				if (life && puppet::SlippedHold(true, r.restrained, static_cast<int>(life->GetLifeState()), (swapHeld && !anew) || unmet)) {
					if (now - r.slippedAt >= 1.0) {
						r.slippedAt = now;
						logger::info("npcs: the server's NPC {:08X} '{}' was not held here (life state 0, thought restrained): this game's engine ran it{}", formId, actor->GetName(),
							gates::Get().puppetHeldAcrossLoad ? ": restrained again (PuppetHeldAcrossLoad)" : "");
					}
					if (gates::Get().puppetHeldAcrossLoad) {
						HoldStill(actor, true);
					}
				}
				if (const auto* pkg = actor->GetCurrentPackage(); gates::Get().puppetSlotsHeld && REL::Module::IsVR() && pkg && pkg->GetFormID() != replica::kDoNothing && now - r.pickNoted >= 0.25) {
					r.pickNoted = now;
					NotePicked(actor, pkg);
					if (!actor->IsInCombat() && r.furniture == 0) {
						HoldStill(actor, false);
					} else {
						ParkBase(actor);
					}
				}
				// the run-once slot emptied (a fight's start, an alias, a cell move, a process level): before, his story package came up from under
				// it; now DoNothing lies there. Said once per time; filled again when he neither fights nor sits (that put would end either).
				if (gates::Get().puppetSlotsHeld && REL::Module::IsVR()) {
					const auto* process = actor->GetActorRuntimeData().currentProcess;
					const auto* mh = process ? process->middleHigh : nullptr;
					const auto* base = process ? process->currentPackage.package : nullptr;
					const bool  empty = mh && !mh->runOncePackage.package && base && base->GetFormID() == replica::kDoNothing;
					if (!empty) {
						r.slotEmpty = false;
					} else {
						if (!r.slotEmpty) {
							r.slotEmpty = true;
							static std::uint32_t s_said = 0;
							if (++s_said <= 400) {
								logger::info("npcs: the server's NPC {:08X} '{}' lost the package the client put on it, and stays on the DoNothing under it: no story package came up: never left to this game (PuppetSlotsHeld)",
									formId, actor->GetName());
							}
						}
						if (!actor->IsInCombat() && r.furniture == 0) {
							HoldStill(actor, false);
						}
					}
				}
			}
			if ((r.flags & sk::net::kNpcDead) && !actor->IsDead()) {
				++g_actions.kills;
				if (!coop::CreditedDeath(actor)) {  // a foe the party killed dies by our player's hand (quests, kill counts)
					brawl::bodies::KillHere(actor, "the authority");  // the authority says it died; play it here too
					coop::FinishFlightDeath(actor, "the authority's death");
				}
			}
			// Furniture: the authority's NPC sits/works; have ours use the same furniture so the engine
			// plays the real animations, and don't drag it around while it's seated.
			auto occupied = actor->GetOccupiedFurniture().get();
			const std::uint32_t using_ = occupied ? occupied->GetFormID() : 0;
			const auto*         ast = actor->AsActorState();
			const auto          sitState = ast ? ast->GetSitSleepState() : RE::SIT_SLEEP_STATE::kNormal;
			const bool          sitting = sitState == RE::SIT_SLEEP_STATE::kIsSitting || sitState == RE::SIT_SLEEP_STATE::kIsSleeping;
			const bool          onTheWay = sitState == RE::SIT_SLEEP_STATE::kWantToSit || sitState == RE::SIT_SLEEP_STATE::kWaitingForSitAnim;
			const bool          holding = r.furniture != 0 && using_ == r.furniture;
			r.leaveAsked = puppetseat::LeaveAsked(r.leaveAsked, using_, holding && sitting);
			// ([Experimental] SeatLoadSettle, round 329) no let-go and no seat entry in the first kSeatLoadSettle of its 3D here: its graph's
			// animation files are still loading (the host's crash at Helgen, docs/re/crash-anim-file-manager.md "The fourth")
			const double        sinceLoad = r.loadedSince < 0.0 ? -1.0 : now - r.loadedSince;
			const bool          loadSettled = !gates::Get().seatLoadSettle || puppet::SeatLoadSettled(sinceLoad);
			// Holding the furniture is not sitting on it: the reservation can stand with the sit state normal (fid-inn-npcs, 2026-11-07:
			// Freya's Orgnar held 0006DEB4 with sit state 0 for all 95 s, the host's and Bjorn's sat; holding was counted as seated
			// here and the seat never taken again). Held that way past kSitWindow: taken again. Held "on the way" (sit state 1 or 2) past
			// puppet::kSitOnTheWay too: restrained 10 s after its activation still in sit state 1, Orgnar stayed so for good, and the engine
			// talks to no one getting into a seat (batch-1117-0147 Bjorn, -0309 the host: every conversation granted, no menu; PuppetRules.h)
			if (holding && !sitting) {
				if (r.holdingSince == 0.0) {
					r.holdingSince = now;
				}
			} else {
				r.holdingSince = 0.0;
			}
			// (r1032, [Experimental] SeatMarkerFromServer) the marker is the server's word; one seated on another marker goes out and in again
			const int  word = puppetseat::MarkerWord(gates::Get().seatMarkerFromServer, quests::SeatMarkersSaid(),
				 statepipe::LedgerValue(sk::net::state::Cls::kSeatMk, formId), r.furniture);
			const bool wrongMarker = puppetseat::WrongMarker(holding && sitting, word >= 0 && holding ? furniture::MarkerOf(actor) : -1, word);
			const bool stuck = wrongMarker || puppet::SeatStuck(holding, sitting, onTheWay, r.holdingSince > 0.0 ? now - r.holdingSince : 0.0);
			// (a conversation with our player waiting on its pose, Talk.cpp: the seat is not taken again under it)
			// (round 40) nor while a party vote holds the world: a seat try in the hold moved Orgnar 12 units in Bjorn's game, "NPCs moved 1 of
			// 2" (party-talk, main 1827fe4c batch-1125-1249); the try comes after the resume
			const bool talkHeld = now - r.talkHeld < 1.5 || vote::Holding() || vote::WantsPause();
			// A corpse takes no seat, and lets go of one it holds. The engine's pick refuses a dead actor that holds a furniture with
			// "disables activation" (CrosshairPickData Valid +0x3BB210: the process' occupiedFurniture +0x208, its base's flag bit 25, as
			// a coffin's DragonPriestCoffinMarker has): stall-mq103-100-take (batch-1117-0402), the Sanctum boss re-seated in his coffin
			// mid-fight in every game died holding it, nothing under any player's pick at his body, the dragonstone never looted.
			// StopInteractingQuick(false) (+0x637260, SE 37752): out of it where it lies, no exit walk.
			const bool dead = actor->IsDead() || (r.flags & sk::net::kNpcDead);
			// (the gym's check, puppet-no-local-harm) a server NPC dead here while the server has it alive: this game's engine killed it
			// (Harm.cpp's rule keeps that from happening; this names it when something got past)
			const bool ownDeath = OwnDeath(formId, actor, r.flags, g_server.contains(formId), now);
			if (ownDeath && !r.localDeathLogged) {
				r.localDeathLogged = true;
				logger::warn("npcs: local death of a server NPC {:08X} '{}': dead here, alive on the server", formId, actor->GetName());
			}
			// (r940) no claim was made of it here, so no refusal comes: the stream is the server's word. Each frame it lies so (noted once, until
			// it is put back or the server has it dead), so a new run of the server that forgot the note gets it again
			if (gates::Get().refusedDeathPutBack && ownDeath) {
				NoteRefused(formId, now, puppet::kLocalDeathGrace);
			}
			// ([Experimental] PuppetSeatAtMarker, round 439; PuppetSeat.h) a seat is taken at the furniture, not where the trailing stream has
			// the puppet: no entry while it is still being walked in (or is a room away: the stream brings it), and the entry's frame does not
			// write the stream's place over the marker the engine has just set it on (npc-place-inn 12-07: Delphine 95 units apart for 45.9 s)
			const bool seatAtMarker = gates::Get().puppetSeatAtMarker;
			bool       enteredNow = false;
			bool       seatHeldBack = false;
			if (seatAtMarker && !dead && r.furniture != 0 && using_ == 0) {
				if (auto* furn = RE::TESForm::LookupByID<RE::TESObjectREFR>(r.furniture)) {
					const float off = actor->GetPosition().GetDistance(furn->GetPosition());
					const auto  rule = puppetseat::EntryRule(off, furn->GetParentCell() == actor->GetParentCell(), now - r.furnitureNamedAt);
					seatHeldBack = rule != puppetseat::Entry::kEnter;
					if (seatHeldBack && r.seatWaitSaid != r.furnitureNamedAt) {
						r.seatWaitSaid = r.furnitureNamedAt;
						logger::info("npcs: {} ({:08X}) furniture {:08X}: no entry yet, {:.0f} units off{} (PuppetSeatAtMarker)", actor->GetName(), formId,
							r.furniture, off, rule == puppetseat::Entry::kStream ? ": too far or another cell, the stream brings it" : ": the stream walks it in");
					}
				}
			}
			if (dead) {
				r.deadAt = r.deadAt > 0.0 ? r.deadAt : now;
				if (!r.corpseLogged && now - r.deadAt > 3.0) {
					r.corpseLogged = true;
					LogCorpse(formId, "a replica dead 3 s");
				}
				if (using_ != 0 && r.furnitureTried >= 0.0) {
					logger::info("npcs: {} ({:08X}) is dead holding furniture {:08X}: let go (a corpse holding it is no pick target)", actor->GetName(), formId, using_);
					actor->StopInteractingQuick(false);
					r.furnitureTried = -1.0;  // (once per death here; the authority's seat is ignored while it lies dead)
				}
			} else if (r.furniture != 0 && (!holding || stuck) && !talkHeld && gates::Get().noSeatInCombat && (r.flags & sk::net::kNpcCombat)) {
				// (mq-run round 49: the gate had no line of its own, so no run could say it ever held a seat back; once per actor here)
				static std::set<std::uint32_t> s_seatHeld;
				if (s_seatHeld.size() < 64 && s_seatHeld.insert(formId).second) {
					logger::info("npcs: {} ({:08X}) not seated on {:08X}: its owner's stream says it is fighting (NoSeatInCombat)", actor->GetName(), formId, r.furniture);
				}
			} else if (r.furniture != 0 && (!holding || stuck) && !talkHeld) {
				// ([Experimental] NoSeatInCombat) no seat entry while the owner's stream says the actor is fighting: Freya's crash at
				// +0D99E30 (docs/re/crash-rider-path-and-job-graph.md) came in the middle of Riverwood's Alvor being entered into his forge and
				// let go every 10-80 s while the host's Alvor fought the host, each swap of his graph in a fight
				// ([Experimental] NpcSeatEntry) a try is due 2 s after the last and not while its re-restraint is pending (PuppetRules.h
				// SeatTryDue: a try every 2 s re-armed the 4 s restraint, and a seat that never took left the puppet's own AI running for good)
				const bool seatEntry = gates::Get().npcSeatEntry;
				// (round 329, SeatLoadSettle) no try at all (its force-default, let-go, entry or activation) in the first seconds of its 3D
				if (!seatHeldBack && loadSettled && (seatEntry ? puppet::SeatTryDue(now, r.furnitureTried, r.restrainAt) : now - r.furnitureTried > 2.0)) {
					r.furnitureTried = now;
					if (auto* furn = RE::TESForm::LookupByID<RE::TESObjectREFR>(r.furniture)) {
						++r.seatTries;
						if (r.seatTries <= 6 || r.seatTries % 10 == 0) {
							auto* pkg = actor->GetCurrentPackage();
							logger::info("npcs: {} ({:08X}) to furniture {:08X}, try {}: {} (using {:08X}, sit state {}, package {:08X}, {:.0f} units off, {})",
								actor->GetName(), formId, r.furniture, r.seatTries, stuck ? "holding it without sitting" : "not on it", using_,
								static_cast<int>(sitState), pkg ? pkg->GetFormID() : 0u, actor->GetPosition().GetDistance(furn->GetPosition()),
								g_server.contains(formId) ? "the server's" : "an owner's");
						}
						if (stuck) {
							actor->NotifyAnimationGraph("IdleForceDefaultState");  // (out of whatever pose holds it, then the seat afresh)
							r.holdingSince = now;
						}
						// ([Experimental] NpcSeatEntry) stuck holding it in sit state 1: out of it now, the entry on the next try (2 s on). The
						// force-default in the entry's own frame cancelled the entry's animation: main 1827fe4c's npc-place-inn (batch-1125-1249),
						// Orgnar "entered, marker 0" then "holding its furniture, not sitting (sit state 1)" every 12 s in two games for 80 s
						const bool stuckReset = puppet::SeatTryKind(seatEntry, stuck) == puppet::SeatTry::kReset;
						if (stuckReset) {
							LeaveFurniture(actor, r, using_, now);
						}
						if (!stuckReset && puppet::FurnitureAction(r.furniture, using_, false, now - r.letGoAt) == puppet::Furniture::kLetGo) {
							LeaveFurniture(actor, r, using_, now);  // (round 17) another furniture than the server's: out of it first
						}
						// ([Experimental] PuppetSeatHeld, round 463; PuppetSeat.h) the puppet is unrestrained only for an entry that starts in
						// this frame: an entry that waits (-4) or that the engine refuses (-1) leaves it restrained, so the engine's own AI never
						// gets a window to seat it by itself (npc-place-inn 12-07: one game's Orgnar walked into the chair on its own clock), and
						// no activation (it never seats an NPC); the entry is the puppet path whatever NpcSeatEntry says
						// ([Experimental] PuppetSeatHeld productionized by r760: the entry is always the path; its off path, the activation's
						// unrestrained window, is gone)
						const bool letGoNow = stuckReset || r.letGoAt == now;
						const bool seatLiftInCall = puppet::LiftRule(gates::Get().seatLiftInCall) == puppet::Lift::kInCall;
						const bool entryOk = !letGoNow && loadSettled && puppet::EntryAllowed(static_cast<int>(sitState), using_, now - r.letGoAt, now - r.enteredAt);
						if (stuckReset) {
							// (the next try is the entry: SeatTryDue, 2 s on, nothing pending)
						} else if (!seatLiftInCall && puppet(formId) && puppetseat::UnrestrainForTry(entryOk && word != puppetseat::kNoWord)) {
							// (NpcPuppet) a restrained actor does not take a seat by activation: unrestrained for the moment of it (the
							// fid-inn-npcs run: Orgnar seated in every game but holding the chair in two of three), restrained again below
							replica::Unrestrain(actor, "a seat's activation");
							// (a server-driven NPC walks to a lean marker or a counter: more time to take it; the 2026-11-03 gym run had
							// Orgnar holding his lean marker unseated in two of three games after 1.5 s)
							r.restrainAt = now + (g_server.contains(formId) ? 4.0 : 1.5);
							r.activatedAt = now;
						}
						// ([Experimental] NpcSeatEntry) the engine's own entry, in this frame (FurnitureEntry.h): an activation never seats an NPC
						// (TESFurniture::Activate is the player's only, docs/re/FURNITURE.md); it took the seat only when the unrestrained
						// puppet's own package happened to pick it (npc-place-inn batch-1125-0338: never, in two of three games). The activation
						// stays the fallback when the entry cannot start (no free marker, no full AI process here).
						// (round 40, PuppetRules.h EntryAllowed) the entry only from standing, holding nothing, a second after the last let-go
						// and entry: a let-go and an entry in one try, the old seat's get-up still playing, crashed three games in the
						// AnimationFileManager's job (docs/re/crash-anim-file-manager.md); -4: this try waits
						// (r907, [Experimental] SeatLiftInCall) a server NPC's restraint is off for the entry's call only: the entry sets sit state
						// 3 and puts it on the marker before it returns (+0x5DDE30, no life-state test of its own: docs/re/AI.md 26), and the
						// enter animation is the graph's, which a restrained actor plays. No 4 s window, no frame for its own AI.
						// (r1032) no word of its marker yet: the entry waits (puppetseat::kNoWord), as it waits its settle
						int marker = stuckReset ? -3 : !entryOk ? -4 : word == puppetseat::kNoWord ? puppetseat::kNoWord : 0;
						furniture::Tried tried;  // (r1126)
						if (marker == 0) {
							// (r1126, SeatEndsRide) the server has it in this seat: off the cart it rode here, else the engine refuses the seat
							if (const auto on = actor->GetActorRuntimeData().unk1E8;
								puppetseat::SeatEndsRide(gates::Get().seatEndsRide && g_server.contains(formId), on, g_riders.contains(formId))) {
								furniture::EndRide(actor);
								logger::info("npcs: {} ({:08X}) furniture {:08X}: taken off its vehicle (+1E8 {:08X}, now {:08X}) for the server's seat (SeatEndsRide)", actor->GetName(),
									formId, r.furniture, on, actor->GetActorRuntimeData().unk1E8);
							}
							if (seatLiftInCall && puppet(formId)) {
								replica::InCallLift lift(actor, "a seat's entry");
								marker = furniture::Enter(actor, furn, word, &tried);
							} else {
								marker = furniture::Enter(actor, furn, word, &tried);
							}
						}
						if (marker >= 0 || marker == -2) {
							r.enteredAt = now;
							enteredNow = true;
						}
						if (!stuckReset && marker < 0 && marker != -2) {
							// (PuppetSeatHeld) no entry this try: restrained again at once if this try unrestrained it (-1), the next try on the
							// bounded schedule (0.25 s while the entry waits its settle, 2 s after a refusal), never a window for its own AI
							if (r.restrainAt > 0.0 && r.activatedAt == now) {
								replica::Restrain(actor, "the seat's entry did not start");
								r.restrainAt = 0.0;
							}
							r.furnitureTried = now - (puppet::kSeatRetry - puppetseat::NextTryIn(marker));
							if (r.seatTries <= 6 || r.seatTries % 10 == 0) {
								logger::info("npcs: {} ({:08X}) furniture {:08X}: {}, kept restrained, next try in {:.2f} s (PuppetSeatHeld)", actor->GetName(), formId, r.furniture,
									marker == -4 ? "the entry waits" : marker == puppetseat::kNoWord ? "no marker of it from the server yet, the entry waits" :
									word >= 0 ? "its marker is held here or the engine refused the entry" : "the engine refused the entry", puppetseat::NextTryIn(marker));
							}
						}
						if (stuckReset) {
							logger::info("npcs: {} ({:08X}) furniture {:08X}: {} (sit state {}): let go, the entry on the next try", actor->GetName(), formId, r.furniture,
								wrongMarker ? std::format("on another marker than the server's {}", word) : std::string("held without sitting"), static_cast<int>(sitState));
						} else if (seatEntry && (r.seatTries <= 6 || r.seatTries % 10 == 0)) {
							logger::info("npcs: {} ({:08X}) furniture {:08X}: {}", actor->GetName(), formId, r.furniture,
								marker >= 0  ? std::format("entered, marker {}{}, now {:.0f} units off", marker, word >= 0 ? " (the server's)" : "", actor->GetPosition().GetDistance(furn->GetPosition())) :
								marker == -2 ? furniture::Why(furn, tried) :
								marker == puppetseat::kNoWord ? std::string("waits for the server's word of its marker") :
								marker == -4 ? std::format("waits (sit state {}, holding {:08X}, {:.1f} s since the let-go, {:.1f} s since its 3D): the entry on a later try", static_cast<int>(sitState), using_, now - r.letGoAt, sinceLoad) :
								               std::string("no direct entry (no free marker or no full AI process here): activated"));
						}
					}
				}
			} else if (using_ != 0 && (seatAtMarker ? puppetseat::Release(using_, r.furniture, now - r.enteredAt, now - r.letGoAt) == puppetseat::Leave::kNow :
			                           puppet::FurnitureAction(r.furniture, using_, false, now - r.letGoAt) == puppet::Furniture::kLetGo &&
			                               (!gates::Get().npcSeatEntry || puppet::LetGoAllowed(now - r.enteredAt))) && loadSettled && !vote::Holding() && !vote::WantsPause()) {
				// (round 17) the authority got up, or holds another: let go of this one, not only the pose (IdleForceDefaultState alone
				// left the engine's occupied furniture set: Delphine seated in two games for a whole party-talk scene)
				logger::info("npcs: {} ({:08X}) holds furniture {:08X}, the server says {:08X}: let go (sit state {}, {:.1f} s since its 3D)", actor->GetName(), formId, using_,
					r.furniture, static_cast<int>(sitState), sinceLoad);
				actor->NotifyAnimationGraph("IdleForceDefaultState");
				LeaveFurniture(actor, r, using_, now);
			}
			if (r.furniture == 0 || sitting) {
				r.seatTries = 0;
			}
			// (not dragged around while it holds the furniture: the engine walks it on and plays the sit; PuppetSeatAtMarker: nor in the entry's frame)
			const bool seated = seatAtMarker ? puppetseat::SeatKeepsPlace(holding, enteredNow) : holding;
			// A seat ends the stream's walk: the walk's speed stays in the graph otherwise (locomotion::Set's hook writes it every frame, and
			// a seated puppet is not driven, so nothing set it back). npc-place-inn batch-1125-1118: Freya's entry took 7.4 s, the server's
			// walk to the counter drove Orgnar meanwhile, and he sat for the whole scene with Speed 275 (anim 0.0 against the server's).
			if (puppet::SeatEndsWalk(seated, r.moving)) {
				r.moving = false;
				locomotion::Clear(formId);
				actor->NotifyAnimationGraph("moveStop");
				actor->SetGraphVariableFloat("Speed", 0.0f);
				actor->SetGraphVariableFloat("Direction", 0.0f);
			}
			// restrained again once it really sits (the engine's sit state, not just the furniture reserved: the reservation
			// comes at activation, before the walk and the sit animation, and restraining then froze Orgnar short of his lean
			// marker in two of three games, 2026-11-03), or when the window runs out; one holding its furniture without the sit
			// yet gets up to kSitWindow more (restrained mid-approach it holds the seat and never sits)
			const bool waitMore = holding && !sitting && now - r.activatedAt < kSitWindow + 4.0;
			if (r.restrainAt > 0.0 && ((holding && sitting) || (now >= r.restrainAt && !waitMore))) {
				replica::Restrain(actor, "the seat's or the fight's window over");  // (the seat is taken, or the moment passed: a puppet again; never a corpse)
				if (r.furniture != 0) {
					logger::info("npcs: {} ({:08X}) restrained again {:.1f} s after the activation: {} (sit state {})", actor->GetName(), formId,
						now - r.activatedAt, holding && sitting ? "seated" : holding ? "holding its furniture, not sitting" : "not on its furniture",
						static_cast<int>(sitState));
				}
				r.restrainAt = 0.0;
			}
			// Just through a door here on its own (this game's story walked it there): its 3D is queued again; neither
			// parked nor warped for 2 s (m7n: Hadvar, walking into Alvor's house on his own package in a relaunched
			// Bjorn's game, re-parked every 0.5 s and warped; the game crashed in his QueuedCharacter, SkyrimVR.exe+02756A9).
			// (r1150, [Experimental] GridLineNoHold, PuppetRules.h CellChange) an outdoor grid line is no door: with its 3D and controller up it is written on
			const void* const here3d = actor->Get3D();
			if (actor->GetParentCell() != r.cell) {
				auto*                  cell = actor->GetParentCell();
				const auto*            world = cell && cell->IsExteriorCell() ? actor->GetWorldspace() : nullptr;
				const puppet::CellSeen seen{ .looked = true, .known = cell != nullptr, .exterior = cell && cell->IsExteriorCell(), .world = world ? world->GetFormID() : 0u,
					.cell = cell ? cell->GetFormID() : 0u };
				const auto hold = puppet::CellChange(gates::Get().gridLineNoHold, r.cellSeen, seen, cell && cell->IsAttached(), actor->Is3DLoaded() && here3d, here3d == r.cell3d,
					r.loadedSince < 0.0 ? -1.0 : now - r.loadedSince, actor->GetCharController() != nullptr);
				NoteCellChange(formId, r, seen, hold, here3d, now);
				r.cell = cell;
				r.cellSeen = seen;
				if (hold != puppet::CellHold::kNone) {
					r.cellAt = now;
				}
			}
			r.cell3d = here3d;
			const bool settlingIn = now - r.cellAt < puppet::kCellSettle;
			// (dead here, whatever the stream says: a corpse is not walked. A copy that died before its authority's death (the server refuses
			// a game's kill of its live foe) was warped along the server's live foe, 1600 units in a minute, with no pick ever on it:
			// stall-mq103-100-take batch-1117-0904. The authority's death follows; until then the body lies where it fell)
			if (!(r.flags & sk::net::kNpcDead) && !dead && !seated && !settlingIn) {
				// (one on its way to furniture keeps what the activation gave it: the cart seats, the chairs)
				if (puppet(formId) && actor->IsInCombat() && !(r.flags & sk::net::kNpcCombat) && now - r.combatHeld >= 1.5) {  // (not one StatePipe holds in a fight)
					actor->StopCombat();  // (NpcPuppet) its own combat AI never picks a fight: the owner's stream says whether it fights
					++g_actions.puppetCalmed;
				}
				// (NpcPuppet: driven from the stream every frame, whatever package something gave it; restrained, it does not path on its own)
				// A puppet its authority has fighting (kNpcCombat) keeps the combat package its StartCombat gave it here (StatePipe puts it in
				// combat with our player, or with the stand-in of its target): parking it on DoNothing again ended that combat a moment later,
				// so in the games whose player the foe was not biting the foes showed calm and the player out of combat (batch-1109-1751
				// combat-continuity-ends/leave: Bjorn's and Freya's wolves re-parked every 0.25 s, StartCombat again every 1 s, never both
				// in combat at one look). Restrained and warped every frame, its own AI still decides nothing.
				// (round 2, batch-1109-2235: keyed on the batch's combat bit and the engine's IsInCombat it never held in Bjorn's and Freya's
				// games, still re-parked; now on StatePipe's own want, said every pass while it wants the puppet fighting here)
				const bool fightingPuppet = puppet(formId) && now - r.combatHeld < 1.5;
				if (r.furniture != 0 || fightingPuppet || (Parked(actor, r, now) || puppet(formId))) {
					const double bufNow = BufNow(r, now);
					// (r772) a dragon the server flies (its `fly` word, kept whatever FlyState): its steps over a gap may be the fastest flight
					auto sampled = r.buf.Sample(bufNow, g_fly.contains(formId));
					// (r769, [Experimental] PuppetTeleportSnap, PuppetPlace.h) a jump its buffer crossed (Interp.h IsTeleport), taken once when the copy
					// has its controller: shown at once (the Corrector's blend forgotten); below, if its new place is held, the copy stands at the jump's
					// near side. (r772) The jump is the buffer's track's (the stream as it came, through the render's restarts); a nearer near side
					// (the server's own last place before it, come late) puts a held copy there once more
					const bool snap = gates::Get().puppetTeleportSnap;
					const bool controller = actor->GetCharController() != nullptr;
					const auto jumpNow = snap ? puppet::TakeJump(sampled, r.jumpTaken, controller) : puppet::Jump::kNone;
					if (jumpNow == puppet::Jump::kNew) {
						r.corr.Reset();
						if (++r.jumps <= 8 || r.jumps % 50 == 0) {
							const auto& ja = sampled.jumpFrom.rootPos;
							const auto& jb = sampled.jumpTo.rootPos;
							logger::info("npcs: {} ({:08X}) the server's place jumped {:.0f} units in {} tick(s), ({:.0f},{:.0f},{:.0f}) -> ({:.0f},{:.0f},{:.0f}), {:.2f} s ago: no movement makes that (IsTeleport): shown as a jump, jump {} (PuppetTeleportSnap)",
								actor->GetName(), formId, puppet::Distance(ja, jb), sampled.jumpTo.tick - sampled.jumpFrom.tick, ja.x, ja.y, ja.z, jb.x, jb.y, jb.z, sampled.jumpAgo,
								r.jumps);
						}
					} else if (jumpNow == puppet::Jump::kNearer && (++r.nearer <= 8 || r.nearer % 50 == 0)) {
						const auto& ja = sampled.jumpFrom.rootPos;
						logger::info("npcs: {} ({:08X}) the server's last place before its jump came late: tick {}, ({:.0f},{:.0f},{:.0f}), {} tick(s) before the far side (PuppetTeleportSnap, {})",
							actor->GetName(), formId, sampled.jumpFrom.tick, ja.x, ja.y, ja.z, sampled.jumpTo.tick - sampled.jumpFrom.tick, r.nearer);
					}
					if (gates::Get().corrections) {  // late data that disagrees blends in over ~0.3 s instead of popping (Interp.h Corrector)
						sampled.pose.rootPos = r.corr.Apply(sampled.pose.rootPos, sampled.velocity, bufNow);
					}
					// (GetUpGlide) the first write after the server's ragdoll handed it back starts from where the engine's get-up
					// stood it, not with a warp to the server's place (docs/design/ragdoll.md "Blend and sync, round 3")
					if (r.bodyOwned) {
						r.bodyOwned = false;
						r.warpPrev = -1.0f;
						const auto          at = actor->GetPosition();
						const sk::net::Vec3 gap{ at.x - sampled.pose.rootPos.x, at.y - sampled.pose.rootPos.y, 0.0f };
						const float         len = std::sqrt(gap.x * gap.x + gap.y * gap.y);
						const bool          glide = gates::Get().getupGlide && len < brawl::knock::kGlideMax;
						if (glide) {
							r.glide = gap, r.glideAt = now;
						}
						// (where the engine's get-up stood him: the melee scenes compare it between games, ragdoll_sync handback_spread)
						logger::info("npcs: {} ({:08X}) handed back by the server's ragdoll {:.1f} units from the server's place{} (at {:.1f}, {:.1f})", actor->GetName(),
							formId, len, glide ? ": glides there" : "", at.x, at.y);
					}
					if (r.glideAt >= 0.0) {
						const float left = brawl::knock::GlideLeft(now - r.glideAt);
						if (left <= 0.0f) {
							r.glideAt = -1.0;
						} else {
							sampled.pose.rootPos.x += r.glide.x * left, sampled.pose.rootPos.y += r.glide.y * left;
						}
					}
					// ([Experimental] PuppetSafeWarp, PuppetRules.h PlaceRule) no write that jumps the actor to a place that may lie in a
					// cell not attached here, and none before its character controller exists: batch-1125-0843's host crash, the cart
					// horse 000BB971 written 14000 units into Helgen and its queued 3D load running the pending warp (docs/re/crash-cart-horse.md)
					// (r769) the decision is PuppetPlace.h Placement's: the same PlaceRule; with PuppetTeleportSnap off it writes the sample or holds,
					// as before
					auto*               pc = RE::PlayerCharacter::GetSingleton();
					const auto          here = actor->GetPosition();
					const sk::net::Vec3 actorAt{ here.x, here.y, here.z };
					const sk::net::Vec3 playerAt = pc ? sk::net::Vec3{ pc->GetPosition().x, pc->GetPosition().y, pc->GetPosition().z } : sampled.pose.rootPos;
					// ([Experimental] FlyState, round 303) a dragon the server flies, loaded here: its reach is the loaded grid
					const bool flyer = gates::Get().flyState && g_fly.contains(formId) && actor->Is3DLoaded();
					// (r1055, [Experimental] PlaceByCell) a jump asks whether the cell it goes to is attached here, not how far off it is
					const auto hereAt = [&](const sk::net::Vec3& a_to) {
						puppet::Here ask{ .byCell = gates::Get().placeByCell };
						if (ask.byCell && puppet::Distance(actorAt, a_to) > puppet::kStepMax) {  // (a step never asks)
							const auto* ownCell = actor->GetParentCell();
							ask.loaded = spawns::CellLoadedAt(pc, a_to.x, a_to.y);
							ask.stands = actor->Is3DLoaded() && ownCell && ownCell->IsAttached();
							ask.tied = g_hitches.contains(formId) || g_riders.contains(formId) || actor->IsOnMount() || actor->IsBeingRidden();
						}
						return ask;
					};
					const auto placeHere = hereAt(sampled.pose.rootPos);
					const auto nearHere = jumpNow != puppet::Jump::kNone ? hereAt(sampled.jumpFrom.rootPos) : puppet::Here{ .byCell = placeHere.byCell };
					const auto place = puppet::Placement(snap, sampled, jumpNow, actorAt, playerAt, controller, flyer, gates::Get().puppetSafeWarp, placeHere, nearHere);
					if (gates::Get().puppetSafeWarp) {
						const float jump = puppet::Distance(actorAt, sampled.pose.rootPos);
						const float fromPlayer = puppet::Distance(playerAt, sampled.pose.rootPos);
						if (flyer && !r.flyReachSaid && fromPlayer > puppet::kLoadedReach && place.place == puppet::Place::kWrite) {
							r.flyReachSaid = true;
							logger::info("npcs: {} ({:08X}) the server flies it: written {:.0f} units from our player (past kLoadedReach {:.0f}: a flyer's reach is the loaded grid; FlyState)",
								actor->GetName(), formId, fromPlayer, puppet::kLoadedReach);
						}
						if (placeHere.byCell && !flyer && jump > puppet::kStepMax && fromPlayer > puppet::kLoadedReach && place.place == puppet::Place::kWrite && now - r.placeByCellLogAt > 1.0) {
							r.placeByCellLogAt = now;
							// (" stands in a cell loaded here, " is kept by the gym's log reader)
							logger::info("npcs: {} ({:08X}) the server's place stands in a cell loaded here, {:.0f} from our player, {:.0f} units off in one frame: written (PlaceByCell)",
								actor->GetName(), formId, fromPlayer, jump);
						}
						if (place.place == puppet::Place::kHold && now - r.placeHeldLogAt > 10.0) {
							r.placeHeldLogAt = now;
							logger::info("npcs: {} ({:08X}) not written here: the server's place is {:.0f} units off in one frame and {:.0f} from our player{} (PlaceRule)",
								actor->GetName(), formId, jump, fromPlayer,
								!controller ? ", no character controller yet" : !placeHere.byCell ? "" : !placeHere.loaded ? ", its cell not loaded here" :
								placeHere.tied ? ", its cell loaded here but it is on a hitch or a mount" : ", its cell loaded here but the copy's own is not");
						}
						if (place.nearSide && (r.jumps <= 8 || r.jumps % 50 == 0)) {
							const auto& jn = place.at.pose.rootPos;
							logger::info("npcs: {} ({:08X}) the jump's new place is held here ({:.0f} from our player): put at its near side, the server's last place before it ({:.0f},{:.0f},{:.0f}), {:.0f} units from where it stood, no speed (PuppetTeleportSnap)",
								actor->GetName(), formId, fromPlayer, jn.x, jn.y, jn.z, puppet::Distance(actorAt, jn));
						}
					}
					if (!place.write) {
						if (place.stopWalk) {
							// (r769, PuppetTeleportSnap) a held copy stands: its walk ends (Speed 0, moveStop) instead of the last speed it was given running
							// on the spot (b440: Irileth held 90 s with the jump's 324,606, which the locomotion hook kept writing)
							replica::Animate(actor, r.moving, sk::net::Vec3{}, actor->GetAngleZ());
						}
						++driven;
						++it;
						continue;
					}
					{
						const auto&        rp = place.at.pose.rootPos;
						const RE::NiPoint3 to{ rp.x, rp.y, rp.z };
						if (r.hasWrote) {
							const float drift = actor->GetPosition().GetDistance(r.wrote);  // moved by something else since our last write
							const float step = to.GetDistance(r.wrote);                     // the stream's own step
							r.driftMax = (std::max)(r.driftMax, drift), r.driftSum += drift;
							r.streamMax = (std::max)(r.streamMax, step), r.streamSum += step;
							++r.driftN;
							r.driftOver += drift > 1.0f ? 1 : 0;
							if (flyer) {
								if (drift > r.flyMovedMax) {
									r.flyMovedMax = drift, r.flyFrom = actor->GetPosition(), r.flyWrote = r.wrote;
								}
								r.flyMoved += drift, ++r.flyFrames;
							}
						}
						r.wrote = to, r.hasWrote = true;
					}
					replica::Drive(actor, r.moving, place.at, true);  // (the sample; or, PuppetTeleportSnap, the jump's near side with no speed)
				}
				DriveFlight(actor, formId, r, now);
				const bool drawn = (r.flags & sk::net::kNpcWeaponDrawn) != 0;
				if (drawn != r.drawn) {
					actor->DrawWeaponMagicHands(drawn);  // the engine plays the draw/sheathe animation
					r.drawn = drawn;
				}
				// Combat actions: play the same action on the replica when the authority starts one.
				std::uint8_t rising = r.flags & ~r.lastFlags;
				if (gates::Get().npcEdges) {
					// one action per toggle of kNpcAction (its kind from the flags), and only while fresh
					rising = 0;
					if (((r.flags ^ prevFlags) & sk::net::kNpcAction) && now - r.flagsAt <= kEdgeLife) {
						const unsigned kinds = r.flags & (sk::net::kNpcAttacking | sk::net::kNpcBow | sk::net::kNpcCasting);
						rising = static_cast<std::uint8_t>(kinds & (~kinds + 1u));  // the lowest kind bit: one action per toggle
					}
				}
				// (a server-driven NPC has no owner's stream: the server's batch toggles play its swings, fights.rs)
				const std::pair<std::uint8_t, const char*> actions[3]{ { sk::net::kNpcAttacking, "attackStart" },
					{ sk::net::kNpcBow, "bowAttackStart" }, { sk::net::kNpcCasting, "BeginCastRight" } };
				for (int k = 0; k < 3; ++k) {
					if (rising & actions[k].first) {
						++g_actions.sent[k];
						auto* st = actor->AsActorState();
						const bool drawnNow = st && st->IsWeaponDrawn();
						g_actions.drawnAtAttack += drawnNow;
						if (!drawnNow && tune::Get("npcs.forceDraw", 1.0f) != 0.0f) {
							actor->DrawWeaponMagicHands(true);  // the graph only accepts attacks with something drawn
						}
						g_actions.accepted[k] += actor->NotifyAnimationGraph(actions[k].second);  // did the graph take it?
					}
				}
				r.lastFlags = r.flags;
			}
			++driven;
			++it;
		}
		// MQ101's ride: each cart at its server-driven horse's hitch, this frame (the horse was just put where the server has it).
		// ([Experimental] RideSeatFromServer, mq-run round 392, RideSeatRules.h) the hitch is on the SERVER's pose of the horse (its
		// stream, sampled), not the horse reference's read-back, whether or not the horse's 3D is here; a cart that is not loaded by its
		// rider is brought to the player (MoveTo, at most every kBring) and placed from the next frame it has its 3D.
		const bool logRide = !g_hitches.empty() && now - g_hitchLogAt >= 1.0;
		const bool rideFromServer = gates::Get().rideSeatFromServer;
		// (r860) the opening's own carts: the carts keyframed, an unloaded cart or rider brought from further while the players ride apart
		const bool keyGate = gates::Get().cartKeyframed;
		const bool bringGate = gates::Get().rideOwnBring && rideFromServer;
		const bool own = g_rideOwn.load();
		// (r860, CartKeyframed) a cart no hitch names any more (the ride is over): its own motion type back on the 3D it was taken from
		for (auto it = g_cartKeys.begin(); it != g_cartKeys.end();) {
			if (std::ranges::any_of(g_hitches, [&](const auto& x) { return x.second.cart == it->first; })) {
				++it;
				continue;
			}
			auto*      cart = RE::TESForm::LookupByID<RE::TESObjectREFR>(it->first);
			auto*      root = cart && cart->Is3DLoaded() ? cart->Get3D() : nullptr;
			const auto step = rideseat::CartStep(keyGate, false, root != nullptr, reinterpret_cast<std::uintptr_t>(root) == it->second.node, true);
			if (step == rideseat::CartMotion::kRestore) {
				const auto back = it->second.motion >= 0 ? static_cast<RE::hkpMotion::MotionType>(it->second.motion) : RE::hkpMotion::MotionType::kDynamic;
				root->SetMotionType(back, true, false, true);
				logger::info("ride: cart {:08X} is the engine's again: motion type {} back (the ride is over)", it->first, static_cast<int>(back));
			} else {
				logger::info("ride: cart {:08X}: the ride is over and its keyframed 3D is gone (nothing to put back)", it->first);
			}
			it = g_cartKeys.erase(it);
		}
		// (r850) each rider in its seat on the pose its cart or horse is drawn at this frame, never a frame apart from it
		const auto seatRiders = [&](std::uint32_t a_on, const rideseat::Pose& a_pose) {
			for (const auto& [riderId, s] : g_riders) {
				auto* rider = s.on == a_on ? spawns::Body(riderId) : nullptr;
				if (rider && !rider->Is3DLoaded() && bringGate && !rider->IsDead() && !rider->IsDisabled() && g_server.contains(riderId)) {
					// (r860, [Experimental] RideOwnBring) a rider not loaded here (its copy is on our own road; the reference stands where
					// the real one was) is brought to our player, as its cart is, and seated from the frame it has its 3D
					static std::map<std::uint32_t, double> s_riderBrought;  // rider -> when it was last brought (game thread, under g_lock)
					const auto seat = rideseat::Seat(a_pose, s.at, s.faceDeg);
					auto*      player = RE::PlayerCharacter::GetSingleton();
					if (player && player->Is3DLoaded() && now - s_riderBrought[riderId] >= rideseat::kBring &&
						rideseat::Bring(true, own, RE::NiPoint3{ seat.at.x, seat.at.y, seat.at.z }.GetDistance(player->GetPosition())) &&
						safemove::Ready(rider, player->GetParentCell() != nullptr, "the ride's rider")) {
						s_riderBrought[riderId] = now;
						const RE::NiPoint3 was = rider->GetPosition();
						safemove::To(rider, player, "the ride's rider");
						logger::info("ride: rider {:08X} is not loaded here (it stood at ({:.0f},{:.0f},{:.0f})) while its seat is at ({:.0f},{:.0f},{:.0f}) by our player: brought to the player",
							riderId, was.x, was.y, was.z, seat.at.x, seat.at.y, seat.at.z);
					}
					continue;
				}
				if (!rider || !rider->Is3DLoaded() || rider->IsDead() || !g_server.contains(riderId)) {
					continue;
				}
				const auto seat = rideseat::Seat(a_pose, s.at, s.faceDeg);
				const RE::NiPoint3 was = rider->GetPosition();
				rider->SetPosition(RE::NiPoint3{ seat.at.x, seat.at.y, seat.at.z }, true);
				rider->SetAngle({ 0.0f, 0.0f, seat.yaw });
				if (logRide) {
					logger::info("ride: rider {} ({:08X}) on {:08X} at ({:.0f},{:.0f},{:.0f}), {:.1f} off before", rider->GetName(), riderId, a_on, seat.at.x, seat.at.y, seat.at.z,
						was.GetDistance(RE::NiPoint3{ seat.at.x, seat.at.y, seat.at.z }));
				}
			}
		};
		for (auto& [horseId, r] : g_replicas) {
			// a lead horse's rider, in the saddle (a cart's are placed with the cart below). Sampled again at this frame's `now`: no time passes
			// for the buffer's clock, so the horse's own sampling is not disturbed and this is the pose it was drawn at
			if (g_server.contains(horseId) && !r.buf.Empty() && std::ranges::any_of(g_riders, [&](const auto& x) { return x.second.on == horseId; })) {
				const auto s = r.buf.Sample(BufNow(r, now));
				seatRiders(horseId, { { s.pose.rootPos.x, s.pose.rootPos.y, s.pose.rootPos.z }, s.pose.rootYaw });
			}
		}
		for (const auto& [horseId, h] : g_hitches) {
			auto* horse = spawns::Body(horseId);
			auto* cart = RE::TESForm::LookupByID<RE::TESObjectREFR>(h.cart);
			if (!cart) {
				unresolved::Ref("ride hitch", quests::ToServer(h.cart), unresolved::kPlaced, "held, moved once it is here");
			}
			if (!cart || !g_server.contains(horseId)) {
				continue;
			}
			rideseat::Pose hpose;
			bool           have = false;
			if (rideFromServer) {
				if (const auto rit = g_replicas.find(horseId); rit != g_replicas.end() && !rit->second.buf.Empty()) {
					const auto s = rit->second.buf.Sample(BufNow(rit->second, now));
					hpose = { { s.pose.rootPos.x, s.pose.rootPos.y, s.pose.rootPos.z }, s.pose.rootYaw };
					have = true;
				}
			}
			if (!have) {
				if (!horse || !horse->Is3DLoaded()) {
					continue;
				}
				const RE::NiPoint3 p = horse->GetPosition();
				hpose = { { p.x, p.y, p.z }, horse->GetAngleZ() };
			}
			// (carts.rs local_to_world: forward is (sin a, cos a), right is (cos a, -sin a))
			const auto         cp = rideseat::Cart(hpose, { h.x, h.y, h.z }, h.dyaw);
			const RE::NiPoint3 at{ cp.at.x, cp.at.y, cp.at.z };
			if (!cart->Is3DLoaded()) {
				static std::map<std::uint32_t, double> s_brought;  // cart -> when it was last brought (game thread, under g_lock)
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (rideFromServer && have && player && player->Is3DLoaded() && !cart->IsDisabled() && now - s_brought[h.cart] >= rideseat::kBring &&
					rideseat::Bring(bringGate, own, at.GetDistance(player->GetPosition())) &&
					safemove::Ready(cart, player->GetParentCell() != nullptr, "the ride's cart")) {
					s_brought[h.cart] = now;
					const RE::NiPoint3 was = cart->GetPosition();
					safemove::To(cart, player, "the ride's cart");
					logger::info("ride: cart {:08X} is not loaded here (it stood at ({:.0f},{:.0f},{:.0f})) while the server has it at ({:.0f},{:.0f},{:.0f}) by our player: brought to the player",
						h.cart, was.x, was.y, was.z, at.x, at.y, at.z);
				}
				continue;
			}
			if (keyGate) {
				// (r860, CartKeyframed) a server puppet: keyframed once per 3D, so no rider, player or cart can push or tip it
				auto*      root = cart->Get3D();
				auto&      k = g_cartKeys[h.cart];
				const auto node = reinterpret_cast<std::uintptr_t>(root);
				if (rideseat::CartStep(true, true, root != nullptr, node == k.node, k.node != 0) == rideseat::CartMotion::kSet) {
					const int  was = MotionOf(root);
					const bool keyed = root->SetMotionType(RE::hkpMotion::MotionType::kKeyframed, true, false, true);
					if (k.node == 0) {
						k.motion = was;  // (its own type, read before the first keyframing; a reload's new 3D has it again)
					}
					k.node = node;
					logger::info("ride: cart {:08X} keyframed ({}; its motion type was {}): the server's puppet, pitch and roll 0", h.cart, keyed ? "done" : "NOT taken", was);
				}
			}
			cart->SetPosition(at);
			cart->SetAngle({ rideseat::CartTilt(keyGate, cart->GetAngleX()), rideseat::CartTilt(keyGate, cart->GetAngleY()), cp.yaw });
			seatRiders(h.cart, cp);
			if (logRide) {
				logger::info("ride: horse {:08X} at ({:.0f},{:.0f},{:.0f}) cart {:08X} at ({:.0f},{:.0f},{:.0f}) (the server's)", horseId, hpose.at.x, hpose.at.y, hpose.at.z,
					h.cart, at.x, at.y, at.z);
			}
		}
		if (logRide) {
			g_hitchLogAt = now;
		}
		MeetFirst(now);  // (r1036: after every hold above)
		static auto nextReport = std::chrono::steady_clock::now() + std::chrono::seconds(5);
		if (std::chrono::steady_clock::now() >= nextReport && !g_replicas.empty()) {
			nextReport = std::chrono::steady_clock::now() + std::chrono::seconds(5);
			std::size_t withFurniture = 0, seatedHere = 0, held = 0, heldFighting = 0;
			const double nowS = NowSeconds();
			for (auto& [id, r] : g_replicas) {
				if (nowS - r.combatHeld < 1.5) {  // (the server's fights: held in combat here, and is it, by the engine)
					++held;
					auto* a = spawns::Body(id);
					heldFighting += a && a->IsInCombat();
				}
				if (r.furniture) {
					++withFurniture;
					auto* a = spawns::Body(id);
					auto  occ = a ? a->GetOccupiedFurniture().get() : RE::NiPointer<RE::TESObjectREFR>{};
					seatedHere += occ && occ->GetFormID() == r.furniture;
				}
			}
			logger::info("npcs: {} replicas driven, {} not loaded here, {} mounts on our AI, {} new (settling), {} using furniture at the authority ({} here too)",
				driven, unloaded, mounts, settling, withFurniture, seatedHere);
			for (auto& [id, r] : g_replicas) {
				if (r.driftN == 0) {
					continue;
				}
				// (one writer: our write is where it stands next frame. Drift > 1 unit = another writer moved it between our writes)
				logger::info("npcs: writers {:08X}: {} frames; moved between our writes mean {:.2f} max {:.1f} units ({} frames over 1); the stream's own step mean {:.2f} max {:.1f}",
					id, r.driftN, r.driftSum / r.driftN, r.driftMax, r.driftOver, r.streamSum / r.driftN, r.streamMax);
				r.driftMax = r.driftSum = r.streamMax = r.streamSum = 0.0f;
				r.driftN = r.driftOver = 0;
			}
			if (held) {
				auto* pl = RE::PlayerCharacter::GetSingleton();
				logger::info("npcs: {} puppet(s) held in a server fight here, {} in combat by the engine; our player in combat {}", held, heldFighting, pl && pl->IsInCombat());
			}
			std::string list;
			for (auto& [id, r] : g_replicas) {
				auto* a = spawns::Body(id);
				auto* pkg = a ? a->GetCurrentPackage() : nullptr;
				list += std::format("{}{} {:08X} pkg {:08X}{}", list.empty() ? "" : "; ", a ? a->GetName() : "?", id, pkg ? pkg->GetFormID() : 0,
					a && a->Is3DLoaded() ? "" : " (not loaded)");
			}
			watchdog::Note("npcs", std::format("{} driven, {} not loaded, {} settling: {}", driven, unloaded, settling, list));
			if (g_reparked || g_unparked) {
				logger::info("npcs: {} replicas parked again (their own package came back), {} frames not warped (still their own)", g_reparked, g_unparked);
				g_reparked = g_unparked = 0;
			}
			logger::info("npcs: actions accepted/sent: attack {}/{} bow {}/{} cast {}/{}; drawn at action {}; kills applied {} [restrain={} forceDraw={}]",
				g_actions.accepted[0], g_actions.sent[0], g_actions.accepted[1], g_actions.sent[1], g_actions.accepted[2], g_actions.sent[2],
				g_actions.drawnAtAttack, g_actions.kills, tune::Get("npcs.restrain", 0.0f), tune::Get("npcs.forceDraw", 1.0f));
			g_actions = {};
			if (const auto all = g_cells.crossed + g_cells.held; all != g_cells.said) {
				g_cells.said = all;
				std::string why;
				for (std::size_t i = 1; i < g_cells.why.size(); ++i) {
					if (g_cells.why[i]) {
						why += std::format("{}{} {}", why.empty() ? "" : ", ", puppet::CellHoldWhy(static_cast<puppet::CellHold>(i)), g_cells.why[i]);
					}
				}
				logger::info("npcs: cell lines so far: {} written on ({} with the same 3D and controller 2 s later, {} changed), {} held [{}] (GridLineNoHold)", g_cells.crossed,
					g_cells.kept, g_cells.lost, g_cells.held, why);
			}
		}
	}

	// (r904, AwayNoAi; kSaveGame, the game thread, before the engine writes a form) The kProcessMe bit is the actor's own saved state: a
	// save written while we hold it clear would load, in any game, with those NPCs frozen. Each is switched on for the save; the rule
	// (HoldAi, the next frame) clears it again, so the engine has at most one update of it.
	void OnSaveGame()
	{
		std::scoped_lock l(g_lock);
		std::size_t      n = 0;
		for (const auto f : g_aiOff) {
			if (auto* a = LocalActor(f); a && !replica::StoryKeepsAiOff(f)) {
				a->EnableAI(true);
				++n;
			}
		}
		if (n) {
			logger::info("npcs: a save is written: {} NPC(s) we hold with no AI are saved with their AI on (AwayNoAi; off again the next frame)", n);
		}
	}

	bool InSession()
	{
		return g_session.load(std::memory_order_relaxed);
	}

	void OnPreLoad()
	{
		g_loading.store(true, std::memory_order_relaxed);
		ForgetWords();
	}

	void OnGameLoaded()
	{
		std::scoped_lock l(g_lock);
		std::erase_if(g_ourHolds, [](std::uint32_t f) { return f >= 0xFF000000u; });  // (a runtime id may name another actor after a load)
		ForgetSwaps();  // (r1034: the load has its own window, g_afterLoad)
		ForgetWords();  // (r1036: nobody of the loaded save has been met)
		g_loading.store(false, std::memory_order_relaxed);
		{
			std::scoped_lock roads(g_roadLock);  // (r1079: the lines of the guards are counted from each load)
			g_endedLines.Clear(), g_resetLines.Clear(), g_putLines.Clear();
		}
		g_ownAway.clear();   // (r1012: likewise; the loaded save has its own characters back, judged again)
		g_unspoken.clear();  // (... and none of them is as old as one held before the load)
		PublishOnExit    pub;
		int cleared = 0;
		for (auto& [formId, r] : g_replicas) {
			if (r.flags & sk::net::kNpcDead) {
				r.flags &= static_cast<std::uint8_t>(~sk::net::kNpcDead);
				++cleared;
			}
		}
		// (r962, PuppetHeldAcrossLoad) the load put the save's life state and package back on every one of them: held again from the first
		// pass, and the mind guards count them as held until then
		if (gates::Get().puppetHeldAcrossLoad && !g_replicas.empty()) {
			int again = 0;
			for (auto& [formId, r] : g_replicas) {
				if (g_server.contains(formId) && r.restrained) {
					r.restrained = false, r.restrainAt = 0.0;
					++again;
				}
			}
			g_afterLoadAt = -1.0;
			g_afterLoad.store(true, std::memory_order_relaxed);
			logger::info("npcs: the server's NPCs after a save's load: {} held here before it are restrained again in the first pass, and held by the mind guards meanwhile (PuppetHeldAcrossLoad)", again);
		}
		if (cleared) {
			logger::info("npcs: a save loaded: {} replica(s)' dead flag from before it dropped (the next batch says again)", cleared);
		}
	}

	void ReleaseAll()
	{
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		for (auto& [formId, r] : g_replicas) {
			Release(formId, r);
		}
		g_replicas.clear();
	}

	// ---- (r911; docs/re/AI.md 27) a fighting puppet's target and combat state are the server's --------------------------------------------
	// The gap r907 found: a restrained puppet's behaviour tree is behind UpdateCombat's life-state test, but its target selectors and the
	// stop test run before it, and StartCombat only adds a target to the group's list. So this game's engine chose, swapped and dropped the
	// puppet's combat target and ended its fight. Closed at the three places the engine decides (PuppetRules.h SelectorRule,
	// EngineJudgesFight, StopRefused), for a puppet in the mirror's list only; everything else reaches the engine unchanged.
	namespace
	{
		std::mutex                                          g_fightLock;
		std::vector<std::pair<RE::FormID, RE::ActorHandle>> g_serverFights;      // (g_fightLock) the mirror's list, replaced every pass
		std::atomic<int>                                    g_managerReset{ 0 };  // inside the CombatManager's reset: every group is deleted after it
		std::mutex                                          g_burstLock;
		puppet::StopBurst                                   g_bursts[32]{};      // (g_burstLock; r1026) the valve's slots: one actor's refusals inside its window
		std::atomic<std::uint32_t>                          g_stopBursts{ 0 }, g_yieldsHeld{ 0 };

		std::string EngineCallers();  // (r962, below: the engine's calls above ours)

		// (r1026) whether the mirror lists any fight of the server's in this game
		bool AnyServerFight()
		{
			std::scoped_lock l(g_fightLock);
			return !g_serverFights.empty();
		}

		// The server's fight of this actor in this game, if the mirror lists it: the handle of the one it fights here.
		bool ServerFightOf(RE::FormID a_puppet, RE::ActorHandle& a_target)
		{
			std::scoped_lock l(g_fightLock);
			for (const auto& [f, t] : g_serverFights) {
				if (f == a_puppet) {
					a_target = t;
					return true;
				}
			}
			return false;
		}

		// The call of the controller's selector update (+0x50E7A0: every selector's update, the sort, the first with a target, then the
		// engine's setter +0x50E480 when that differs) in Actor::UpdateCombat, at +0x62E61C: its one caller.
		struct SelectorsHook
		{
			static void thunk(RE::CombatController* a_ctl)
			{
				if (!REL::Module::IsVR()) {
					// (never reached on flat: InstallFightGuards installs this hook on VR only. The check keeps the engine's setter below, a
					// SkyrimVR.exe 1.4.15 offset, from ever being called on a runtime where it points into other code: flat-players.md)
					func(a_ctl);
					return;
				}
				auto                     say = puppet::TargetSay::kEngine;
				RE::NiPointer<RE::Actor> self, want;
				RE::ActorHandle          h;
				if (a_ctl && gates::Get().puppetTargetFixed) {
					self = a_ctl->attackerHandle.get();
					const bool held = self && ServerFightOf(self->GetFormID(), h);
					if (held) {
						want = h.get();
					}
					// (the setter writes through the controller's actor and its group: both are here, checked, before it is called)
					say = puppet::SelectorRule(true, held, want && a_ctl->combatGroup, want && a_ctl->targetHandle == h);
				}
				if (say == puppet::TargetSay::kEngine) {
					func(a_ctl);
					return;
				}
				if (say == puppet::TargetSay::kSet) {
					using SetTarget_t = void (*)(RE::CombatController*, RE::Actor*);
					static const REL::Relocation<SetTarget_t> set{ REL::Offset(0x50E480) };
					const auto                                had = a_ctl->targetHandle.get();
					set(a_ctl, want.get());
					static std::atomic<std::uint32_t> s_logged{ 0 };
					if (s_logged.fetch_add(1, std::memory_order_relaxed) < 400) {  // (the gym keeps `npcs: the server` lines: the probe puppet-target-fixed reads this one)
						logger::info("npcs: the server's target {:08X} set on {:08X} '{}' here, its controller had {:08X}; this game's target selectors were not consulted: never left to this game's choice (PuppetTargetFixed)",
							want->GetFormID(), self->GetFormID(), self->GetName(), had ? had->GetFormID() : 0u);
					}
				}
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// The call of the stop test (+0x50E2E0: "over" with no target unless mid-attack, or once stopped) in Actor::UpdateCombat, at
		// +0x62E624: its one caller. "Over" there queues task 0x2B, Actor::StopCombat.
		struct StopTestHook
		{
			static bool thunk(RE::CombatController* a_ctl)
			{
				bool held = false;
				if (a_ctl && gates::Get().puppetFightHolds) {
					RE::ActorHandle h;
					const auto      self = a_ctl->attackerHandle.get();
					held = self && ServerFightOf(self->GetFormID(), h);
				}
				return puppet::EngineJudgesFight(true, held) ? func(a_ctl) : false;
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// (r1078, 12-27; docs/re/AI.md 41) The engine's discard of a reference (+0x5B1710: its cell goes and it is not persistent, or it is
		// deleted): StopCombat at +0x5B17FF, a few calls later its handle is released and its form id set to 0. That StopCombat is the
		// last call that can take the actor out of its combat group (the group finds it by its handle): refused, the group keeps a member
		// whose actor is gone, and the engine's combat music reads through it (+0x7D1EEB -> +0x681253) and crashes. The actor is named
		// for that one call, on this thread.
		inline constexpr std::uintptr_t kDiscardStop = 0x5B17FF;
		thread_local const RE::Actor*   t_discarding = nullptr;

		void DiscardStopThunk(RE::Actor* a_this)
		{
			using Stop_t = void (*)(RE::Actor*);
			const auto* was = std::exchange(t_discarding, a_this);
			(*reinterpret_cast<Stop_t**>(a_this))[0xE7](a_this);  // (the call it replaces: vfunc 0xE7, StopCombatHook for a Character)
			t_discarding = was;
		}

		// Whether the discard's StopCombat stands at its site in this build (`call qword ptr [rax+738h]`), and nobody else's hook.
		bool DiscardSiteIsOurs()
		{
			return REL::Module::IsVR() && puppet::IsStopCombatCall(reinterpret_cast<const std::uint8_t*>(REL::Relocation<std::uintptr_t>{ REL::Offset(kDiscardStop) }.address()));
		}

		// Character's StopCombat (vfunc 0xE7 in VR; +0x62E790): no test of the restraint, it destroys the controller. Every engine path
		// that ends an actor's fight calls it through the vtable (task 0x2B, a move to another cell +0x5DC650, a bleedout's end in
		// Actor::Update, the group's stop-all +0x796180, packages and scripts).
		struct StopCombatHook
		{
			static void thunk(RE::Actor* a_this)
			{
				if (a_this && gates::Get().puppetStopRefused) {
					RE::ActorHandle h;
					const bool      held = ServerFightOf(a_this->GetFormID(), h);
					const bool      unloading = puppet::UnloadEndsFight(gates::Get().puppetUnloadStops, t_discarding == a_this);
					if (held && unloading) {
						static std::atomic<std::uint32_t> s_unloads{ 0 };
						if (s_unloads.fetch_add(1, std::memory_order_relaxed) < 200) {
							logger::info("npcs: the server's fight of {:08X} '{}' has no copy here any more: this game unloads it, so its combat controller goes with it; the server's fight is not touched (PuppetUnloadStops)",
								a_this->GetFormID(), a_this->GetName());
						}
					}
					if (puppet::StopRefused(true, held, held && a_this->IsDead(), g_managerReset.load(std::memory_order_relaxed) > 0,
							held && leveledpick::OursDown(a_this->GetFormID()), unloading)) {
						// (r1026, 12-25; PuppetRules.h StopBurstLetsThrough; docs/re/AI.md 38) the valve: a caller that asks again and again
						// inside one frame waits for the stop (the yield's guard sweep +0x7996F0 froze two games for good on build 463). The
						// 16th such refusal is let through, once and loudly: a wrong moment the mirror corrects, not a frozen game.
						bool burst = false;
						{
							const auto       nowMs = std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
							std::scoped_lock l(g_burstLock);
							burst = puppet::StopBurstLetsThrough(gates::Get().stopBurstValve, g_bursts, a_this->GetFormID(), nowMs);
						}
						if (burst) {
							const auto n = g_stopBursts.fetch_add(1, std::memory_order_relaxed) + 1;
							logger::warn("npcs: STOP BURST {}: {} refusals of a StopCombat on {:08X} '{}' inside {} ms: a caller of the engine's waits for the stop ({}); let through once so this game does not freeze. The server has not ended its fight: the mirror starts it again (StopBurstValve)",
								n, puppet::kStopBurstN, a_this->GetFormID(), a_this->GetName(), puppet::kStopBurstMs, EngineCallers());
							func(a_this);
							return;
						}
						static std::atomic<std::uint32_t> s_logged{ 0 };
						if (s_logged.fetch_add(1, std::memory_order_relaxed) < 200) {
							logger::info("npcs: the server's fight of {:08X} '{}' kept here: a StopCombat on it was refused, the server has not ended it: never left to this game (PuppetStopRefused)",
								a_this->GetFormID(), a_this->GetName());
						}
						return;
					}
				}
				func(a_this);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// (r1026, 12-25; docs/re/AI.md 38; PuppetRules.h YieldRuns) The player's yield +0x6D0E40(player, forced), at its two callers:
		// the end of a sheathe in combat (a tail jump at +0x6D1C81, from +0x6D1C50) and a guard's arrest greeting (a call at +0x5D8821).
		// It ends NPCs' fights by this game's engine alone, and its guard sweep (+0x7996F0) never ends while a guard's StopCombat is
		// refused. While the server has a fight here it is not run: both callers ignore what it returns.
		using Yield_t = std::uint64_t (*)(RE::PlayerCharacter*, bool);
		Yield_t g_yield = nullptr;

		std::uint64_t YieldThunk(RE::PlayerCharacter* a_player, bool a_forced)
		{
			if (!puppet::YieldRuns(gates::Get().yieldIsServers, AnyServerFight())) {
				const auto n = g_yieldsHeld.fetch_add(1, std::memory_order_relaxed) + 1;
				if (n <= 100) {  // (the gym keeps `npcs: the server` lines: the probe r1026 reads this one)
					logger::info("npcs: the server's fights stand: the player's yield ({}) is not run by this game's engine while the server has a fight here, so no fight is ended and no arrest started by this game alone (YieldIsServers; {} so far)",
						a_forced ? "a guard's arrest greeting" : "the weapon put away in a fight", n);
				}
				return 0;
			}
			return g_yield ? g_yield(a_player, a_forced) : 0;
		}

		// The CombatManager's reset (+0x7D3320: a load, a new game): each group stops every member (+0x796180, called at +0x7D33BF), then
		// every group is deleted (+0x7D09B0). A StopCombat refused in there would leave a controller pointing at a freed group.
		struct ResetStopHook
		{
			static void thunk(void* a_group)
			{
				g_managerReset.fetch_add(1, std::memory_order_relaxed);
				func(a_group);
				g_managerReset.fetch_sub(1, std::memory_order_relaxed);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// The address of the call at `a_site` when it is an E8 call that reaches `a_fn` in this build; 0 otherwise (left alone).
		std::uintptr_t FightSite(std::uintptr_t a_site, std::uintptr_t a_fn)
		{
			if (!REL::Module::IsVR()) {
				return 0;  // (the sites are SkyrimVR.exe 1.4.15's; InstallFightGuards returns before this on flat: left alone)
			}
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_site) }.address();
			const auto op = assault::HookOp(reinterpret_cast<const std::uint8_t*>(at), at, REL::Relocation<std::uintptr_t>{ REL::Offset(a_fn) }.address());
			if (op != 0xE8) {
				logger::warn("npcs: fight guards: +0x{:X} is not the call of +0x{:X} in this build (another plugin's hook?): left alone", a_site, a_fn);
				return 0;
			}
			return at;
		}
	}

	void SetServerFights(std::vector<std::pair<RE::FormID, RE::ActorHandle>> a_fights)
	{
		std::scoped_lock l(g_fightLock);
		g_serverFights = std::move(a_fights);
	}

	void NoteEngineChose(RE::Actor* a_puppet, RE::Actor* a_server, RE::Actor* a_has)
	{
		static std::atomic<std::uint32_t> s_logged{ 0 };
		if (!a_puppet || !a_server || s_logged.fetch_add(1, std::memory_order_relaxed) >= 200) {
			return;
		}
		if (a_has) {
			logger::info("npcs: the server's target for {:08X} '{}' is {:08X} but its controller here has {:08X}: this game's engine chose its target",
				a_puppet->GetFormID(), a_puppet->GetName(), a_server->GetFormID(), a_has->GetFormID());
		} else {
			logger::info("npcs: the server's target for {:08X} '{}' is {:08X} but it is not in combat here: this game's engine ended or refused its fight",
				a_puppet->GetFormID(), a_puppet->GetName(), a_server->GetFormID());
		}
	}

	void InstallFightGuards()
	{
		const auto& g = gates::Get();
		if (!g.puppetTargetFixed && !g.puppetFightHolds && !g.puppetStopRefused && !g.yieldIsServers) {
			logger::info("npcs: fight guards off (PuppetTargetFixed, PuppetFightHolds, PuppetStopRefused, YieldIsServers all 0): a puppet's combat target and its fight's end are this game's engine's, as before");
			return;
		}
		if (!REL::Module::IsVR()) {
			// (flat: the call sites and the vtable slot are read from SkyrimVR.exe 1.4.15 only)
			logger::info("npcs: fight guards NOT installed on flat (their sites are VR 1.4.15's): a puppet's target is said again once a second by the combat mirror, a correction");
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-fight-guards" };  // its own (AllocTrampoline again would replace another hook's)
		tramp.create(128);  // (r1026: five 14-byte entries now; r1078: and one 8-byte address)
		bool selectors = false, stopTest = false, stop = false;
		if (g.puppetTargetFixed) {
			if (const auto at = FightSite(0x62E61C, 0x50E7A0)) {
				SelectorsHook::func = tramp.write_call<5>(at, SelectorsHook::thunk);
				selectors = true;
			}
		}
		if (g.puppetFightHolds) {
			if (const auto at = FightSite(0x62E624, 0x50E2E0)) {
				StopTestHook::func = tramp.write_call<5>(at, StopTestHook::thunk);
				stopTest = true;
			}
		}
		if (g.puppetStopRefused) {
			// (only with the reset's bracket in place: without it a refused stop in the reset leaves a controller on a freed group)
			if (const auto at = FightSite(0x7D33BF, 0x796180)) {
				ResetStopHook::func = tramp.write_call<5>(at, ResetStopHook::thunk);
				if (g.puppetUnloadStops && !DiscardSiteIsOurs()) {
					// (as for the reset's bracket: a refusal without its exception crashes the game at the next unload of a fighting copy)
					logger::warn("npcs: fight guards: +0x{:X} is not the discard's StopCombat in this build (another plugin's hook?): left alone, and StopCombat is NOT refused for a puppet (PuppetUnloadStops)", kDiscardStop);
				} else {
					if (g.puppetUnloadStops) {  // (before the refusal it is the exception to)
						(void)tramp.write_call<6>(REL::Relocation<std::uintptr_t>{ REL::Offset(kDiscardStop) }.address(), &DiscardStopThunk);
					}
					REL::Relocation<std::uintptr_t> vt{ RE::VTABLE_Character[0] };
					StopCombatHook::func = vt.write_vfunc(0xE7, StopCombatHook::thunk);
					stop = true;
					logger::info("npcs: a StopCombat on a server's fighter this game unloads is {} (PuppetUnloadStops)", g.puppetUnloadStops ? "let through: the discard's call at +0x5B17FF is bracketed" : "refused too");
				}
			}
		}
		int yields = 0;
		if (g.yieldIsServers) {
			const auto fn = REL::Relocation<std::uintptr_t>{ REL::Offset(0x6D0E40) }.address();
			for (const std::uintptr_t site : { std::uintptr_t{ 0x6D1C81 }, std::uintptr_t{ 0x5D8821 } }) {
				const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(site) }.address();
				const auto op = assault::HookOp(reinterpret_cast<const std::uint8_t*>(at), at, fn);
				if (!op) {
					logger::warn("npcs: fight guards: +0x{:X} does not reach the player's yield +0x6D0E40 in this build (another plugin's hook?): left alone; only StopBurstValve stands before its guard sweep there", site);
					continue;
				}
				g_yield = reinterpret_cast<Yield_t>(op == 0xE9 ? tramp.write_branch<5>(at, YieldThunk) : tramp.write_call<5>(at, YieldThunk));
				++yields;
			}
		}
		logger::info("npcs: the server's fights are guarded from this game's engine: target selectors {} (PuppetTargetFixed), stop test {} (PuppetFightHolds), StopCombat {} (PuppetStopRefused), the player's yield {} (YieldIsServers: {} of 2 callers), a burst of refused stops {} (StopBurstValve)",
			selectors ? "not consulted for a puppet" : "the engine's", stopTest ? "not asked for a puppet" : "the engine's", stop ? "refused for a puppet" : "the engine's",
			yields ? "not run while the server has a fight here" : "the engine's", yields, g.stopBurstValve ? "let through once at the 16th" : "refused to the end");
	}

	// ---- (r913; docs/re/AI.md 28) a restrained server NPC in view is not thought for by this game's engine --------------------------------
	// The restraint is tested where a fight starts, a knock-down starts and the mover takes its speed (AI.md 26), not before the AI process
	// update: Actor::Update (+0x5DEE70) calls it for every living actor whose knock state is 0, who is not talking to the player and whose
	// package is not the engine's DoNothing type. So this game's engine picked the puppet's package, ran its procedure and decided its
	// weapon, its equipment and its hellos. Closed where the engine decides (PuppetRules.h EngineProcesses, EnginePicks, EngineEvaluates),
	// for a restrained actor the server streams or drives and nobody else.
	namespace
	{
		std::uintptr_t g_pickStub = 0;      // +0x64C170's first instruction, then a jump back behind it
		std::uintptr_t g_evaluateStub = 0;  // +0x5E3990's first three, then a jump back behind them
		std::uintptr_t g_resetStub = 0;     // (r962) +0x64E9D0's first four
		std::uintptr_t g_endStub = 0;       // (r962) +0x5EAE90's first three
		std::uintptr_t g_slotStub = 0;      // (r962) +0x644510's first three

		// (never a wait on g_lock: IsReplica / IsServerDriven read the published view when the lock is another thread's)
		// a_byDefault: held by nothing but our pass's missing word (r1036): the lines that say "the server's NPC" are not said of it
		void MindOf(RE::Actor* a_actor, bool& a_serverNpc, bool& a_restrained, bool* a_byDefault = nullptr)
		{
			a_serverNpc = a_restrained = false;
			if (a_byDefault) {
				*a_byDefault = false;
			}
			if (!a_actor || a_actor->IsPlayerRef()) {
				return;
			}
			const auto& g = gates::Get();
			// (r1010, ServerMadeRules.h) the lists have a server-made character under its NetId, not under its copy's own form id
			const bool session = g_session.load(std::memory_order_relaxed);
			const auto copy = CopyFor(a_actor);
			a_serverNpc = Servers(a_actor, copy, [](std::uint32_t a_id) { return IsReplica(a_id) || IsServerDriven(a_id); });
			const auto* st = a_actor->AsActorState();
			const int life = st ? static_cast<int>(st->GetLifeState()) : puppet::kLifeDead;
			a_restrained = st && puppet::HeldMind(life, g.puppetSlotsHeld && replica::LiftedInCall() == a_actor,
									 (g.puppetHeldAcrossLoad && g_afterLoad.load(std::memory_order_relaxed)) || servermade::HeldFresh(g.puppetServerMade, session, copy.fresh) ||
										 puppet::HeldAcrossSwap(g.puppetHeldAcrossSwap, session, SwapOpen(a_actor->GetFormID())));
			if (!(a_serverNpc && a_restrained) && puppet::HeldMind(life, false, true) && puppet::HeldByDefault(g.puppetHeldFirstFrames, session, g.noLocalAi, a_serverNpc, WordOn(a_actor))) {
				a_serverNpc = a_restrained = true;
				if (a_byDefault) {
					*a_byDefault = true;
				}
			}
		}

		// (r1036) a guard had an engine call for an actor no pass of ours has met: refused, or let through (the red). Counted here on whatever
		// thread it is, said by the pass (SayFirst).
		void NoteFirst(RE::Actor* a_actor, FirstCall a_call, bool a_refused)
		{
			if (!a_actor || a_actor->IsPlayerRef() || replica::LiftedInCall() == a_actor) {
				return;
			}
			const auto* st = a_actor->AsActorState();
			const int   life = st ? static_cast<int>(st->GetLifeState()) : puppet::kLifeDead;
			if (!puppet::EngineHadItFirst(g_session.load(std::memory_order_relaxed), life, replica::OwnEvaluateDepth() > 0, WordOn(a_actor))) {
				return;
			}
			std::scoped_lock l(g_firstLock);
			auto&            f = g_first[a_actor->GetFormID()];
			f.life = life;
			++(a_refused ? f.refused : f.ran)[a_call];
		}

		// Once per actor (the first 400): the probe's line.
		void NoteNotProcessed(RE::Actor* a_actor)
		{
			static std::atomic<std::uint32_t>     s_count{ 0 };
			static std::mutex                     s_lock;
			static std::unordered_set<RE::FormID> s_seen;
			if (s_count.load(std::memory_order_relaxed) >= 400) {
				return;
			}
			{
				std::scoped_lock l(s_lock);
				if (!s_seen.insert(a_actor->GetFormID()).second) {
					return;
				}
			}
			s_count.fetch_add(1, std::memory_order_relaxed);
			const auto* pkg = a_actor->GetCurrentPackage();
			logger::info("npcs: the server's NPC {:08X} '{}' is not processed by this game's engine from here on (its package here {:08X}): no package picked, no procedure run, nothing drawn, sheathed, equipped or said by this game: never left to this game (PuppetNoProcess)",
				a_actor->GetFormID(), a_actor->GetName(), pkg ? pkg->GetFormID() : 0u);
		}

		// (r916; docs/re/AI.md 29; [Experimental] PuppetIdleStopRetry, PuppetQueuedTalkDropped) The two things the update not run did
		// before anything it decides, for the NPC it is not run for (PuppetRules.h RetriesIdleStop, DropsQueuedTalk):
		//  - a forced idle stop the graph refused is asked again, by the engine's own call at the place the engine made it (the update's
		//    first act: middleHigh+0x330 -> AIProcess::StopCurrentIdle(actor, true), +0x6548C0, which clears the request, sends the stop
		//    action and sets the request again only when the graph still refuses). It reads the graph and the default objects, nothing
		//    of the AI: an idle the server's next command stops does stop.
		//  - a conversation the engine queued for later (high+0x464: SetDialogueWithPlayer on an actor with no 3D) is dropped, as the
		//    update itself drops it when this game's player is out of reach (in reach it started it: one game's choice). A talk with
		//    a server NPC opens on the server's word (Talk.cpp).
		void ServeNotProcessed(RE::AIProcess* a_process, RE::Actor* a_actor)
		{
			if (!REL::Module::IsVR()) {
				return;  // (reached from the mind guards' hooks only, which are VR's: the idle stop below is a VR 1.4.15 offset)
			}
			const auto& g = gates::Get();
			if (auto* mh = a_process->middleHigh; mh && puppet::RetriesIdleStop(g.puppetIdleStopRetry, true, mh->unk330)) {
				using Stop_t = void (*)(RE::AIProcess*, RE::Actor*, bool);
				static const REL::Relocation<Stop_t> stop{ REL::Offset(0x6548C0) };  // (VR 1.4.15, as the hooks are: only reached from them)
				stop(a_process, a_actor, true);
				static std::atomic<std::uint32_t> s_logged{ 0 };
				if (s_logged.fetch_add(1, std::memory_order_relaxed) < 200) {
					logger::info("npcs: the server's NPC {:08X} '{}' had a forced idle stop the graph refused: asked again here, the engine's update that retried it is not run for it ({}): never left to this game (PuppetIdleStopRetry)",
						a_actor->GetFormID(), a_actor->GetName(), mh->unk330 ? "refused again, asked next frame" : "taken");
				}
			}
			if (auto* high = a_process->high; high && puppet::DropsQueuedTalk(g.puppetQueuedTalkDropped, true, high->unk464)) {
				high->unk464 = false;
				static std::atomic<std::uint32_t> s_logged{ 0 };
				if (s_logged.fetch_add(1, std::memory_order_relaxed) < 200) {
					logger::info("npcs: the server's NPC {:08X} '{}' had a conversation queued by this game's engine (opened before its 3D was here): dropped, its talks open on the server's word: never left to this game (PuppetQueuedTalkDropped)",
						a_actor->GetFormID(), a_actor->GetName());
				}
			}
		}

		// Whether this frame's process update is not the engine's to run. Then only the update's own last step is done (+0x64C2A0, the
		// hour it was last processed: nothing "catches up" on the day it is handed back).
		bool NotProcessed(RE::AIProcess* a_process, RE::Actor* a_actor)
		{
			if (!gates::Get().puppetNoProcess || !REL::Module::IsVR()) {
				return false;  // (flat: the hook that asks is not installed, and the stamp below is a VR 1.4.15 offset)
			}
			bool npc = false, held = false, byDefault = false;
			MindOf(a_actor, npc, held, &byDefault);
			if (puppet::EngineProcesses(true, npc, held)) {
				return false;
			}
			if (a_process) {
				using Stamp_t = void (*)(RE::AIProcess*);
				static const REL::Relocation<Stamp_t> stamp{ REL::Offset(0x64C2A0) };
				stamp(a_process);
				ServeNotProcessed(a_process, a_actor);
			}
			if (byDefault) {
				NoteFirst(a_actor, kFirstUpdate, true);
			} else {
				NoteNotProcessed(a_actor);
			}
			return true;
		}

		// Actor::Update's call of the process update for a living actor (+0x64A7B0, which goes to the high process' +0x668390), at +0x5DF3BA.
		// (Its other call, at +0x5DF4BD, is the dying and dead path: left alone.)
		struct ProcessHook
		{
			static void thunk(RE::AIProcess* a_process, RE::Actor* a_actor)
			{
				if (!NotProcessed(a_process, a_actor)) {
					NoteFirst(a_actor, kFirstUpdate, false);
					func(a_process, a_actor);
				}
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// ... and the same update with a time step (+0x64B4A0 -> +0x66A280), at +0x5DF3A9: its one caller.
		struct ProcessStepHook
		{
			static void thunk(RE::AIProcess* a_process, RE::Actor* a_actor, float a_step)
			{
				if (!NotProcessed(a_process, a_actor)) {
					NoteFirst(a_actor, kFirstUpdate, false);
					func(a_process, a_actor, a_step);
				}
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// (r947; docs/re/AI.md 29; [Experimental] PuppetNoBlocked) Actor::Update's call of +0x5E4DB0, at +0x5DEFA6: the MovementBlocked
		// package for an actor this game's player walks into. Not made for a restrained server NPC: the engine clears the flag right
		// after the call either way, so nothing is left pending.
		struct BlockedHook
		{
			static void thunk(RE::Actor* a_actor)
			{
				bool npc = false, held = false, byDefault = false;
				MindOf(a_actor, npc, held, &byDefault);
				if (puppet::EngineMakesBlocked(gates::Get().puppetNoBlocked, npc, held)) {
					func(a_actor);
					return;
				}
				if (byDefault) {
					return;
				}
				static std::atomic<std::uint32_t> s_logged{ 0 };
				if (s_logged.fetch_add(1, std::memory_order_relaxed) < 100) {
					logger::info("npcs: the server's NPC {:08X} '{}' is in our player's way: this game's engine makes no package for that (PuppetNoBlocked)",
						a_actor->GetFormID(), a_actor->GetName());
				}
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// The package pick's entry (+0x64C170; by process level it goes to +0x6702D0 / +0x6919A0 / +0x650AD0). True = the package changed.
		bool PickThunk(RE::AIProcess* a_process, RE::Actor* a_actor, bool a_force)
		{
			if (gates::Get().puppetNoPick) {
				bool npc = false, held = false, byDefault = false;
				MindOf(a_actor, npc, held, &byDefault);
				if (!puppet::EnginePicks(true, npc, held, replica::OwnEvaluateDepth() > 0)) {
					if (byDefault) {
						NoteFirst(a_actor, kFirstPick, true);
						return false;
					}
					static std::atomic<std::uint32_t> s_logged{ 0 };
					if (s_logged.fetch_add(1, std::memory_order_relaxed) < 200) {
						const auto* pkg = a_actor->GetCurrentPackage();
						logger::info("npcs: the server's NPC {:08X} '{}' keeps its package {:08X} here: this game's package pick was not made{}: never left to this game (PuppetNoPick)",
							a_actor->GetFormID(), a_actor->GetName(), pkg ? pkg->GetFormID() : 0u, a_force ? " (a forced one)" : "");
					}
					return false;
				}
			}
			NoteFirst(a_actor, kFirstPick, false);
			return reinterpret_cast<bool (*)(RE::AIProcess*, RE::Actor*, bool)>(g_pickStub)(a_process, a_actor, a_force);
		}

		// Actor::EvaluatePackage's entry (+0x5E3990): before it picks it stops the current idle, clears the furniture and, with a_resetAI,
		// ends the interrupt package and the fight.
		void EvaluateThunk(RE::Actor* a_actor, bool a_immediate, bool a_resetAI)
		{
			if (gates::Get().puppetNoEvaluate) {
				bool npc = false, held = false, byDefault = false;
				MindOf(a_actor, npc, held, &byDefault);
				if (!puppet::EngineEvaluates(true, npc, held, replica::OwnEvaluateDepth() > 0)) {
					// (a request is dropped, not kept: buffered, Actor::Update would bring it back every frame)
					a_actor->GetActorRuntimeData().boolBits.reset(RE::Actor::BOOL_BITS::kEvpBuffered, RE::Actor::BOOL_BITS::kResetAI);
					if (byDefault) {
						NoteFirst(a_actor, kFirstEvaluate, true);
						return;
					}
					static std::atomic<std::uint32_t> s_logged{ 0 };
					if (s_logged.fetch_add(1, std::memory_order_relaxed) < 200) {
						logger::info("npcs: the server's NPC {:08X} '{}' was not re-evaluated here: this game's EvaluatePackage ({}{}) was refused, its idle and its seat stay the server's: never left to this game (PuppetNoEvaluate)",
							a_actor->GetFormID(), a_actor->GetName(), a_immediate ? "now" : "buffered", a_resetAI ? ", reset" : "");
					}
					return;
				}
			}
			NoteFirst(a_actor, kFirstEvaluate, false);
			reinterpret_cast<void (*)(RE::Actor*, bool, bool)>(g_evaluateStub)(a_actor, a_immediate, a_resetAI);
		}

		// (r962) who asked: the calls above ours inside SkyrimVR.exe, as +0x offsets. It names the engine's road in the next run's log.
		std::string EngineCallers()
		{
			void*       at[12]{};
			const auto  n = CaptureStackBackTrace(1, 12, at, nullptr);
			const auto  game = REL::Module::get().base();
			std::string out;
			for (int i = 0, said = 0; i < n && said < 6; ++i) {
				const auto a = reinterpret_cast<std::uintptr_t>(at[i]);
				HMODULE    in{};
				if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, static_cast<LPCSTR>(at[i]), &in) &&
					reinterpret_cast<std::uintptr_t>(in) == game) {
					out += std::format("{}+0x{:X}", said++ ? " < " : "", a - game);
				}
			}
			return out.empty() ? std::string("not the engine's code") : out;
		}

		// (r962, PuppetSlotsHeld) Actor::EndInterruptPackage (+0x5EAE90), passed on: it empties the run-once slot, and the DoNothing under it holds.
		// Only said, with its caller: the road by which build 458's story packages came up.
		void EndInterruptThunk(RE::Actor* a_actor, bool a_skipDialogue)
		{
			bool npc = false, held = false, byDefault = false;
			MindOf(a_actor, npc, held, &byDefault);
			if (npc && held && !byDefault) {
				if (SayRoad(g_endedLines, a_actor, _ReturnAddress())) {
					logger::info("npcs: the server's NPC {:08X} '{}' has its put package ended by this game's engine, asked by {} (PuppetSlotsHeld)", a_actor->GetFormID(), a_actor->GetName(),
						EngineCallers());
				}
			}
			reinterpret_cast<void (*)(RE::Actor*, bool)>(g_endStub)(a_actor, a_skipDialogue);
		}

		// (r962, PuppetSlotsHeld) +0x64E9D0: stop the idle, clear the furniture, empty the base slot, pick again by the pickers' own entries.
		void ResetThunk(RE::AIProcess* a_process, RE::Actor* a_actor)
		{
			bool npc = false, held = false, byDefault = false;
			MindOf(a_actor, npc, held, &byDefault);
			if (puppet::EngineResetsPackage(gates::Get().puppetSlotsHeld, npc, held, replica::OwnEvaluateDepth() > 0)) {
				NoteFirst(a_actor, kFirstReset, false);
				reinterpret_cast<void (*)(RE::AIProcess*, RE::Actor*)>(g_resetStub)(a_process, a_actor);
				return;
			}
			if (byDefault) {
				NoteFirst(a_actor, kFirstReset, true);
				return;
			}
			if (SayRoad(g_resetLines, a_actor, _ReturnAddress())) {
				logger::info("npcs: the server's NPC {:08X} '{}' had its package reset by this game's engine: refused, nothing stopped, nothing picked; asked by {}: never left to this game (PuppetSlotsHeld)",
					a_actor->GetFormID(), a_actor->GetName(), EngineCallers());
			}
		}

		// (r962, PuppetSlotsHeld) +0x644510, the one writer of both package slots (a_slot: the lock, then the package).
		void SlotThunk(void* a_slot, RE::TESPackage* a_pkg, RE::TESObjectREFR* a_target, RE::Actor* a_actor)
		{
			const auto original = reinterpret_cast<void (*)(void*, RE::TESPackage*, RE::TESObjectREFR*, RE::Actor*)>(g_slotStub);
			const auto asked = a_pkg ? a_pkg->GetFormID() : 0u;
			if (a_actor && asked != replica::kDoNothing && gates::Get().puppetSlotsHeld) {
				bool npc = false, held = false, byDefault = false;
				MindOf(a_actor, npc, held, &byDefault);
				if (byDefault && g_loading.load(std::memory_order_relaxed)) {
					// (r1036) a save being read puts its packages back: data, nobody runs; the load's own first pass parks every one (r962)
					original(a_slot, a_pkg, a_target, a_actor);
					return;
				}
				if (puppet::SlotPackage(true, npc, held, replica::OwnEvaluateDepth() > 0, asked, replica::kDoNothing) != asked) {
					if (auto* still = RE::TESForm::LookupByID<RE::TESPackage>(replica::kDoNothing)) {
						if (byDefault) {
							NoteFirst(a_actor, kFirstPut, true);
							original(a_slot, still, nullptr, a_actor);
							return;
						}
						if (SayRoad(g_putLines, a_actor, _ReturnAddress())) {
							logger::info("npcs: the server's NPC {:08X} '{}' was to get package {:08X} (type {}) from this game's engine: DoNothing put instead; asked by {}: never left to this game (PuppetSlotsHeld)",
								a_actor->GetFormID(), a_actor->GetName(), asked, a_pkg ? static_cast<int>(a_pkg->packData.packType.get()) : -1, EngineCallers());
						}
						original(a_slot, still, nullptr, a_actor);
						return;
					}
				}
			}
			if (a_actor && a_pkg && asked != replica::kDoNothing && !g_loading.load(std::memory_order_relaxed)) {
				NoteFirst(a_actor, kFirstPut, false);
			}
			original(a_slot, a_pkg, a_target, a_actor);
		}

		// The address of the call at `a_site` when it is an E8 call that reaches `a_fn` in this build; 0 otherwise (left alone).
		std::uintptr_t MindSite(std::uintptr_t a_site, std::uintptr_t a_fn)
		{
			if (!REL::Module::IsVR()) {
				return 0;  // (the sites are SkyrimVR.exe 1.4.15's; InstallMindGuards returns before this on flat: left alone)
			}
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_site) }.address();
			const auto op = assault::HookOp(reinterpret_cast<const std::uint8_t*>(at), at, REL::Relocation<std::uintptr_t>{ REL::Offset(a_fn) }.address());
			if (op != 0xE8) {
				logger::warn("npcs: mind guards: +0x{:X} is not the call of +0x{:X} in this build (another plugin's hook?): left alone", a_site, a_fn);
				return 0;
			}
			return at;
		}

		// An entry hook, KnockProbe's way: the entry's first five bytes are whole instructions with no RIP-relative operand (read from the
		// binary, checked here with the two after them); they run from a stub that jumps back behind them, and the entry jumps to a_thunk.
		// The stub's address; 0 when the entry is not the one read (left alone).
		std::uintptr_t MindEntry(SKSE::Trampoline& a_tramp, std::uintptr_t a_off, const std::uint8_t (&a_entry)[7], std::uintptr_t a_thunk, std::size_t a_whole = 5)
		{
			if (!REL::Module::IsVR()) {
				return 0;  // (the entries are SkyrimVR.exe 1.4.15's; InstallMindGuards returns before this on flat: left alone)
			}
			const auto entry = REL::Relocation<std::uintptr_t>{ REL::Offset(a_off) }.address();
			if (std::memcmp(reinterpret_cast<const void*>(entry), a_entry, sizeof a_entry) != 0) {
				logger::warn("npcs: mind guards: +0x{:X} does not start as read from SkyrimVR.exe 1.4.15 (another plugin's hook?): left alone", a_off);
				return 0;
			}
			// (a_whole, r962: the first instructions that end at or past the fifth byte; 5 or 6)
			auto* stub = static_cast<std::uint8_t*>(a_tramp.allocate(a_whole + 14));
			std::memcpy(stub, a_entry, a_whole);
			const std::uint8_t jmp[6]{ 0xFF, 0x25, 0x00, 0x00, 0x00, 0x00 };  // jmp [rip+0] -> the address after it
			std::memcpy(stub + a_whole, jmp, sizeof jmp);
			const std::uintptr_t back = entry + a_whole;
			std::memcpy(stub + a_whole + sizeof jmp, &back, sizeof back);
			a_tramp.write_branch<5>(entry, a_thunk);
			return reinterpret_cast<std::uintptr_t>(stub);
		}
	}

	void ParkUnder(RE::Actor* a_actor) { ParkBase(a_actor); }

	void InstallMindGuards()
	{
		const auto& g = gates::Get();
		if (!g.puppetNoProcess && !g.puppetNoPick && !g.puppetNoEvaluate && !g.puppetNoBlocked && !g.puppetSlotsHeld) {
			logger::info("npcs: mind guards off (PuppetNoProcess, PuppetNoPick, PuppetNoEvaluate, PuppetNoBlocked, PuppetSlotsHeld all 0): a restrained server NPC's packages and procedures are this game's engine's, as before");
			return;
		}
		if (!REL::Module::IsVR()) {
			// (flat: the call sites and the entries are read from SkyrimVR.exe 1.4.15 only)
			logger::info("npcs: mind guards NOT installed on flat (their sites are VR 1.4.15's): a server NPC's own package is parked again by the client within 0.25 s, a correction");
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-mind-guards" };  // its own (AllocTrampoline again would replace another hook's)
		tramp.create(320);
		bool process = false, pick = false, evaluate = false, blocked = false, slots = false;
		if (g.puppetNoProcess) {
			const auto now = MindSite(0x5DF3BA, 0x64A7B0);
			const auto step = MindSite(0x5DF3A9, 0x64B4A0);
			if (now && step) {  // (both or neither: one update left to the engine is the engine's update)
				ProcessHook::func = tramp.write_call<5>(now, ProcessHook::thunk);
				ProcessStepHook::func = tramp.write_call<5>(step, ProcessStepHook::thunk);
				process = true;
			}
		}
		if (g.puppetNoBlocked) {
			if (const auto at = MindSite(0x5DEFA6, 0x5E4DB0)) {
				BlockedHook::func = tramp.write_call<5>(at, BlockedHook::thunk);
				blocked = true;
			}
		}
		if (g.puppetNoPick) {
			// mov [rsp+8],rbx | mov [rsp+0x10],rsi (its first two bytes)
			static constexpr std::uint8_t kPick[7]{ 0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89 };
			g_pickStub = MindEntry(tramp, 0x64C170, kPick, reinterpret_cast<std::uintptr_t>(&PickThunk));
			pick = g_pickStub != 0;
		}
		if (g.puppetNoEvaluate) {
			// mov rax,rsp | push rsi | push rdi | push r14
			static constexpr std::uint8_t kEvaluate[7]{ 0x48, 0x8B, 0xC4, 0x56, 0x57, 0x41, 0x56 };
			g_evaluateStub = MindEntry(tramp, 0x5E3990, kEvaluate, reinterpret_cast<std::uintptr_t>(&EvaluateThunk));
			evaluate = g_evaluateStub != 0;
		}
		if (g.puppetSlotsHeld) {
			// push rbp | push rsi | push rdi | push r14 (6 bytes) | push r15 (its first byte)
			static constexpr std::uint8_t kReset[7]{ 0x40, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41 };
			// mov rax,rsp | push rsi | push rdi | push r14
			static constexpr std::uint8_t kSlot[7]{ 0x48, 0x8B, 0xC4, 0x56, 0x57, 0x41, 0x56 };
			g_resetStub = MindEntry(tramp, 0x64E9D0, kReset, reinterpret_cast<std::uintptr_t>(&ResetThunk), 6);
			g_slotStub = MindEntry(tramp, 0x644510, kSlot, reinterpret_cast<std::uintptr_t>(&SlotThunk));
			// push rsi | push rdi | push r12 | push r14
			static constexpr std::uint8_t kEnd[7]{ 0x40, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56 };
			g_endStub = MindEntry(tramp, 0x5EAE90, kEnd, reinterpret_cast<std::uintptr_t>(&EndInterruptThunk));
			slots = g_resetStub != 0 && g_slotStub != 0;
		}
		logger::info("npcs: the server's NPCs are guarded from this game's engine: the AI process update {} (PuppetNoProcess), the package pick {} (PuppetNoPick), EvaluatePackage {} (PuppetNoEvaluate), the movement-blocked package {} (PuppetNoBlocked), its two package slots {} (PuppetSlotsHeld)",
			process ? "not run for a restrained server NPC" : "the engine's", pick ? "not made for one" : "the engine's", evaluate ? "refused for one" : "the engine's", blocked ? "not made for one" : "the engine's", slots ? "hold DoNothing only" : "the engine's");
	}

	// (r921, 12-21; docs/re/AI.md 30; [Experimental] PuppetLookServer) Where a restrained server NPC looks, and the turn of its body to
	// what it looks at, are the server's (looks.rs: a talker first, then its fight's target, then the nearest eligible player, by the
	// engine's own numbers; ShieldKin.Show kind 7). Before this each game's engine chose from its own view: Actor::ProcessTracking
	// (+0x615EC0) picked this game's player (+0x616D90), only the talker's game had the dialogue slot set (SetDialogueWithPlayer), and
	// only that game's mover was asked to turn (+0x6087B0). Here: those three calls are not made for the puppet, and the server's
	// target is put in the engine's own head-track slot with the engine's own setter (HighProcessData::SetHeadtrackTarget +0x682C50,
	// ClearHeadtrackTarget +0x680C40), so ProcessTracking itself still follows the target and feeds the graph. The heading is the NPC
	// stream's. Rules: PuppetRules.h (EnginePicksLook, EngineTurnsToLook, LookSlot, LookSlotOp, LookPoint).
	namespace
	{
		struct ServerLook
		{
			int           what{ puppet::kLookNothing }, why{ puppet::kSlotDefault };
			std::uint32_t target{};
			RE::NiPoint3  point;
			bool          turn{};
			float         yaw{};
			double        until{};       // NowSeconds() past which the word no longer stands
			bool          ours[2]{};     // this client set the slot last: [0] the default slot, [1] the dialogue slot
			double        readAt{};      // when the engine's own reading is logged (a second after a change; 0: logged)
		};
		std::mutex                                    g_lookLock;  // (the thunks may run off the game thread: never g_lock)
		std::unordered_map<std::uint32_t, ServerLook> g_looks;     // by the server's form id

		// The reference this game shows for a look target: our player, a mate's body, the NPC.
		RE::TESObjectREFR* LookRef(std::uint32_t a_target)
		{
			if ((a_target & 0xFF000000u) == puppet::kLookPlayer) {
				const auto id = static_cast<std::uint16_t>(a_target & 0xFFFF);
				return id == net::MyId() ? static_cast<RE::TESObjectREFR*>(RE::PlayerCharacter::GetSingleton()) : avatars::BodyOf(id);
			}
			return spawns::RefOf(a_target);  // (r1011: an NPC the server made by its NetId too)
		}

		bool LookIsServers(RE::Actor* a_actor)
		{
			bool npc = false, held = false;
			MindOf(a_actor, npc, held);
			return !puppet::EnginePicksLook(gates::Get().puppetLookServer, npc, held);
		}

		// Once per actor (the first 400): the probe's line.
		void NoteLookNotPicked(RE::Actor* a_actor)
		{
			static std::atomic<std::uint32_t>     s_count{ 0 };
			static std::mutex                     s_lock;
			static std::unordered_set<RE::FormID> s_seen;
			if (s_count.load(std::memory_order_relaxed) >= 400) {
				return;
			}
			{
				std::scoped_lock l(s_lock);
				if (!s_seen.insert(a_actor->GetFormID()).second) {
					return;
				}
			}
			s_count.fetch_add(1, std::memory_order_relaxed);
			logger::info("npcs: look: the server's NPC {:08X} '{}' has no look target picked and no turn to one made by this game's engine from here on: where it looks is the server's word: never left to this game (PuppetLookServer)",
				a_actor->GetFormID(), a_actor->GetName());
		}

		// Actor::ProcessTracking's call of the picker (+0x616D90) at +0x616347: RCX the actor, RDX the out pointer (null on entry).
		struct LookPickHook
		{
			static void thunk(RE::Actor* a_actor, RE::TESObjectREFR** a_out)
			{
				if (a_actor && LookIsServers(a_actor)) {
					NoteLookNotPicked(a_actor);
					return;  // (nothing picked: the default slot is only ever the server's)
				}
				func(a_actor, a_out);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// ... its call of the path's look-ahead point (+0x609D90) at +0x6165AD, reached when there is no target: true with the point.
		struct LookPathHook
		{
			static bool thunk(RE::Actor* a_actor, float a_min, float a_max, float a_time, RE::NiPoint3* a_out)
			{
				if (a_actor && LookIsServers(a_actor)) {
					std::scoped_lock l(g_lookLock);
					const auto       it = g_looks.find(quests::ToServer(ListId(a_actor)));
					if (it != g_looks.end() && a_out && puppet::LookPoint(it->second.what, puppet::LookLive(NowSeconds(), it->second.until))) {
						*a_out = it->second.point;
						return true;
					}
					return false;
				}
				return func(a_actor, a_min, a_max, a_time, a_out);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// ... and its call of the body's turn to the look point (+0x6087B0) at +0x616646 (its answer is not read there).
		struct LookTurnHook
		{
			static bool thunk(RE::Actor* a_actor, RE::NiPoint3* a_point, float a_tolerance)
			{
				if (a_actor && LookIsServers(a_actor)) {
					return true;  // (the heading is the NPC stream's, the same on every screen)
				}
				return func(a_actor, a_point, a_tolerance);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		std::uintptr_t LookSite(std::uintptr_t a_site, std::uintptr_t a_fn)
		{
			if (!REL::Module::IsVR()) {
				return 0;  // (the sites are VR 1.4.15's)
			}
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_site) }.address();
			if (assault::HookOp(reinterpret_cast<const std::uint8_t*>(at), at, REL::Relocation<std::uintptr_t>{ REL::Offset(a_fn) }.address()) != 0xE8) {
				logger::warn("npcs: look guards: +0x{:X} is not the call of +0x{:X} in this build (another plugin's hook?): left alone", a_site, a_fn);
				return 0;
			}
			return at;
		}

		bool g_lookGuards = false;  // the three sites are written
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h; down here for g_looks: g_replicas' made ones and the names go in OnNewSession)
	{
		std::size_t n = 0;
		{
			std::scoped_lock l(g_lock);
			// (g_server and g_replicas stand until this server's own list replaces them whole: cleared here, this game would run those characters)
			n += g_hitches.size() + g_riders.size() + g_fly.size();
			g_hitches.clear(), g_riders.clear(), g_fly.clear();
			g_rideSeats = rideseat::SeatTable{};
			g_rideOwn = false;
			std::scoped_lock k(g_flyFormsLock);
			g_flyForms.clear();
		}
		{
			std::scoped_lock l(g_refusedLock);
			n += g_killedAt.size();
			g_killedAt.clear();
		}
		std::scoped_lock l(g_lookLock);
		n += g_looks.size();
		g_looks.clear();
		return n;
	}

	void InstallLookGuards()
	{
		if (!gates::Get().puppetLookServer) {
			logger::info("npcs: look guards off (PuppetLookServer 0): where a server NPC looks and its turn to it are each game's engine's, as before");
			return;
		}
		if (!REL::Module::IsVR()) {
			logger::info("npcs: look guards NOT installed on flat (their sites are VR 1.4.15's): the server's look word is not applied here");
			return;
		}
		const auto pick = LookSite(0x616347, 0x616D90), path = LookSite(0x6165AD, 0x609D90), turn = LookSite(0x616646, 0x6087B0);
		if (!pick || !path || !turn) {  // (all or none: a pick left to the engine would fight the server's slot)
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-look-guards" };
		tramp.create(64);
		LookPickHook::func = tramp.write_call<5>(pick, LookPickHook::thunk);
		LookPathHook::func = tramp.write_call<5>(path, LookPathHook::thunk);
		LookTurnHook::func = tramp.write_call<5>(turn, LookTurnHook::thunk);
		g_lookGuards = true;
		logger::info("npcs: look guards installed: a restrained server NPC's look target is not picked, its path point not taken and its body not turned to it by this game's engine; the server's word is put in the engine's head-track slot (PuppetLookServer)");
	}

	void SetServerLook(std::uint32_t a_npc, int a_what, int a_why, std::uint32_t a_target, const RE::NiPoint3& a_point, bool a_turn, float a_yaw, double a_ttl)
	{
		if (!g_lookGuards || !a_npc) {
			return;  // (key 0, flat, or a site not as read: the word is not applied; the engine's own look stands)
		}
		const double     now = NowSeconds();
		std::scoped_lock l(g_lookLock);
		auto&            e = g_looks[a_npc];
		const bool       changed = e.what != a_what || e.why != a_why || e.target != a_target || e.until == 0.0;
		e.what = a_what, e.why = a_why, e.target = a_target, e.point = a_point, e.turn = a_turn, e.yaw = a_yaw;
		e.until = now + a_ttl;
		if (changed) {
			e.readAt = now + puppet::kLookReadAfter;
			logger::info("npcs: look: the server's word for {:08X}: {} {:08X} (slot {}){}", a_npc,
				a_what == puppet::kLookActor ? "looks at" : a_what == puppet::kLookPoint ? "looks at a point, target" : "looks at nothing, target", a_target, a_why,
				a_turn ? std::format(", its body turned to {:.0f} deg by the server", a_yaw * 57.29578f) : std::string{});
		}
	}

	void ApplyServerLooks()
	{
		if (!g_lookGuards || !REL::Module::IsVR()) {
			return;
		}
		const double  now = NowSeconds();
		static double s_next = 0.0;
		if (now < s_next) {
			return;
		}
		s_next = now + 0.25;
		using Set_t = void (*)(RE::HighProcessData*, std::uint32_t, RE::TESObjectREFR*);
		using Clear_t = void (*)(RE::HighProcessData*, std::uint32_t, bool);
		static const REL::Relocation<Set_t>   set{ REL::Offset(0x682C50) };    // HighProcessData::SetHeadtrackTarget(type, ref)
		static const REL::Relocation<Clear_t> clear{ REL::Offset(0x680C40) };  // HighProcessData::ClearHeadtrackTarget(type, defaultHold)
		static constexpr int                  kSlots[2]{ puppet::kSlotDefault, puppet::kSlotDialogue };
		std::scoped_lock                      l(g_lookLock);
		for (auto it = g_looks.begin(); it != g_looks.end();) {
			auto&      e = it->second;
			const bool live = puppet::LookLive(now, e.until);
			auto*      actor = spawns::ActorOf(it->first);  // (r1011: one the server made by its NetId too)
			auto*      proc = actor && actor->Is3DLoaded() ? actor->GetActorRuntimeData().currentProcess : nullptr;
			auto*      high = proc ? proc->high : nullptr;
			if (!high || !LookIsServers(actor)) {
				// not here, or not a puppet now (its slots are the engine's again): the word waits; one that has run out is forgotten
				it = live ? std::next(it) : g_looks.erase(it);
				continue;
			}
			auto*      ref = live && e.what == puppet::kLookActor ? LookRef(e.target) : nullptr;
			const int  want = puppet::LookSlot(e.what, e.why, live, ref != nullptr && ref != actor);
			const auto handle = ref ? ref->GetHandle() : RE::ObjectRefHandle{};
			for (int k = 0; k < 2; ++k) {
				const int  slot = kSlots[k];
				const bool has = high->headTracked[slot];
				const int  op = puppet::LookSlotOp(slot, want, has, has && high->headTrackTarget[slot] == handle, e.ours[k]);
				if (op > 0) {
					set(high, static_cast<std::uint32_t>(slot), ref);
					e.ours[k] = true;
				} else if (op < 0) {
					clear(high, static_cast<std::uint32_t>(slot), false);
					e.ours[k] = false;
				}
			}
			if (e.readAt != 0.0 && now >= e.readAt) {
				// the probe's line: what this game's own engine reads for the NPC now (its head-track target and its heading)
				e.readAt = 0.0;
				const auto  got = proc->GetHeadtrackTarget();
				const float deg = actor->GetAngleZ() * 57.29578f;
				const float off = std::fabs(std::remainder(actor->GetAngleZ() - e.yaw, 6.2831855f)) * 57.29578f;
				logger::info("npcs: look: {:08X} as this game's engine reads it: head-track target {} (the server's word: {} {:08X}), heading {:.0f} deg{}", it->first,
					!got ? "none" : ref && got == handle ? "the server's" : "ANOTHER", e.what == puppet::kLookActor ? "actor" : e.what == puppet::kLookPoint ? "point" : "nothing", e.target, deg,
					!e.turn ? std::string{ " (the stream's)" } :
					off <= puppet::kLookReadTolDeg ? std::format(", within {:.0f} deg of the server's {:.0f}", puppet::kLookReadTolDeg, e.yaw * 57.29578f) :
					                                 std::format(", OFF by {:.0f} deg from the server's {:.0f}", off, e.yaw * 57.29578f));
			}
			it = live ? std::next(it) : g_looks.erase(it);
		}
	}
}
