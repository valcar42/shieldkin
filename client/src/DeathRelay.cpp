#include "DeathRelay.h"

#include "Avatars.h"
#include "BrawlBodies.h"
#include "Coop.h"
#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "PuppetRules.h"
#include "Quests.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "StatePipe.h"
#include "Unresolved.h"

#include "sk/net/Delivery.h"

#include <chrono>
#include <deque>
#include <mutex>
#include <set>
#include <string>
#include <vector>
#include <unordered_map>
#include <unordered_set>

namespace shieldkin::deathrelay
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		constexpr std::string_view kNs = "shieldkin.death";
		// A death for an actor not here (yet: a non-persistent actor whose cell isn't loaded, a spawn not placed yet) is held this long, in a
		// bounded holder (docs/design/delivery.md: a fact is held until applicable; the server's fact ledger replays it on a rejoin).
		constexpr double           kKeepSeconds = 30.0 * 60.0;
		constexpr std::size_t      kHeldCap = 4096;
		constexpr std::size_t      kApplyBudget = 32;  // per frame
		constexpr std::size_t      kMaxPerSecond = 20;
		constexpr std::size_t      kMaxToSend = 1024;  // deaths waiting for a connection

		std::mutex                                  g_lock;
		std::deque<sk::net::ModEvent>               g_inbox;
		std::deque<RE::FormID>                      g_toSend;                    // wire ids of actors that died here, by the sink
		sk::net::delivery::Holder<RE::FormID>       g_held(kHeldCap, 0.5);        // game thread: deaths waiting for their actor
		std::set<RE::FormID>                        g_applied;                   // wire ids we killed (or saw dead) for the relay: never echoed
		std::deque<RE::FormID>                      g_streamDead;                // (DeathRelay with the stream's dead flag) seen dead in a snapshot
		std::unordered_set<RE::FormID>              g_streamKnown;               // ... once each (bounded)
		std::uint32_t                               g_fromStream = 0;
		double Seconds() { return std::chrono::duration<double>(Clock::now().time_since_epoch()).count(); }
		std::deque<Clock::time_point>               g_rate;
		std::uint32_t                               g_sent = 0, g_applyLoaded = 0, g_applyUnloaded = 0, g_already = 0;
		// ([Experimental] DeadStayDead, PuppetRules.h DeathRewatch) the deaths applied here (or found applied) in the last kDeathWatch s: game thread
		struct Watch
		{
			double        word = 0.0, tried = 0.0;
			int           tries = 0;
			std::uint32_t run = 0;  // (DeathLedgerOwns) the run of the server whose word it was (g_run)
		};
		std::unordered_map<RE::FormID, Watch> g_watch;
		constexpr std::size_t                 kWatchCap = 512;
		std::uint32_t                         g_rekilled = 0, g_run = 0, g_forgot = 0;
		void WatchDeath(RE::FormID a_wire, double a_now)
		{
			if (gates::Get().deadStayDead && (g_watch.size() < kWatchCap || g_watch.contains(a_wire))) {
				g_watch[a_wire] = Watch{ a_now, a_now, 0, g_run };
			}
		}
		// (DeathLedgerOwns) the server says this actor is alive: its watch here goes (game thread)
		void Unwatch(RE::FormID a_wire, const char* a_why)
		{
			if (gates::Get().deathLedgerOwns && g_watch.erase(a_wire) > 0) {
				++g_forgot;
				logger::info("deathrelay: {:08X}: the death remembered here is no longer the server's ({}): not killed again", a_wire, a_why);
			}
		}

		RE::FormID WireOf(RE::Actor* a)
		{
			return a->GetFormID() < 0xFF000000u ? a->GetFormID() : (gates::Get().netIds ? spawns::AnyNetId(a) : 0u);
		}
		bool IsRep(RE::Actor* a)
		{
			return npcs::IsReplica(a) || (a->GetFormID() >= 0xFF000000u && npcs::IsReplica(WireOf(a)));
		}
		RE::Actor* Find(RE::FormID a_wire)
		{
			return servermade::Made(a_wire) ? spawns::Lookup(a_wire) : spawns::OwnElseMade(a_wire);
		}

		struct Sink final : RE::BSTEventSink<RE::TESDeathEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESDeathEvent* a_e, RE::BSTEventSource<RE::TESDeathEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				// (recorded while not connected too: told once we are, from Update; only when multiplayer is on at all)
				if (!gates::Get().deathRelay || !a_e || !a_e->dead || !a_e->actorDying || !player || !net::Enabled() || statepipe::Owns(sk::net::state::Cls::kDeath)) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* victim = a_e->actorDying->As<RE::Actor>();
				if (!victim || victim == player || avatars::IsBody(victim) || victim->IsPlayerTeammate() || victim->IsSummonedByPlayer()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				const auto wire = WireOf(victim);
				if (!wire || IsRep(victim)) {
					return RE::BSEventNotifyControl::kContinue;  // (another game is its authority: it tells)
				}
				std::scoped_lock l(g_lock);
				if (g_applied.erase(wire) > 0) {
					return RE::BSEventNotifyControl::kContinue;  // we killed it for the relay: not news
				}
				if (g_toSend.size() < kMaxToSend) {
					g_toSend.push_back(wire);
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		Sink g_sink;

		// Kill it here. Loaded foe of the party: by our player's hand (quests, kill counts). Anything else: the engine's Kill, which also
		// works on an actor whose 3D is not loaded (the server's reconcile uses the same native).
		bool Apply(RE::FormID a_wire, RE::Actor* a)
		{
			if (a->IsDead()) {
				++g_already;
				return true;
			}
			{
				std::scoped_lock l(g_lock);
				g_applied.insert(a_wire);
			}
			if (a->Is3DLoaded()) {
				if (!coop::CreditedDeath(a)) {
					// through the bodies' kill: with DeathRagdoll its ragdoll is in the world for the server's death stream to draw
					// (batch-1120-1115: the relay's KillImmediate reached the puppets before the server's death, and the corpse
					// waited "body in the world no" for the rest of the scene)
					brawl::bodies::KillHere(a, "the death relay");
					coop::FinishFlightDeath(a, "died elsewhere");
				}
				++g_applyLoaded;
				logger::info("deathrelay: {} ({:08X}) died elsewhere: killed here (loaded); dead now: {}", a->GetName(), a->GetFormID(), a->IsDead());
			} else {
				sk::net::EngineCmd c;
				c.native = "Actor.Kill";
				c.target = a->GetFormID();
				sk::net::CmdArg arg;
				arg.kind = sk::net::CmdArg::Kind::kForm;
				arg.form = 0;
				arg.str = "Actor";
				c.args.push_back(std::move(arg));
				quests::OnCommand(std::move(c));
				++g_applyUnloaded;
				logger::info("deathrelay: {} ({:08X}) died elsewhere: killed here (not loaded, Actor.Kill)", a->GetName(), a->GetFormID());
			}
			return true;
		}
	}

	void Install()
	{
		if (!gates::Get().deathRelay) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESDeathEvent>(&g_sink);
		}
		logger::info("deathrelay: death sink installed");
	}

	void OnStreamDead(RE::FormID a_wire)
	{
		if (!gates::Get().deathRelay) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_streamKnown.size() > kHeldCap * 2) {
			g_streamKnown.clear();  // (bounded: at worst one more look at each)
		}
		if (g_streamKnown.insert(a_wire).second) {
			g_streamDead.push_back(a_wire);
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h: the rest goes with the ledger's epoch, ForgetOldRun)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (!gates::Get().deathRelay || a_event.ns != kNs || (a_event.name != "dead" && a_event.name != "alive")) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Want(RE::FormID a_wire)
	{
		g_held.Put(sk::net::delivery::FactKey("dead", a_wire), 0, {}, 0.0, Seconds() + kKeepSeconds, a_wire);
	}

	void ForgetOldRun()
	{
		const auto n = g_held.Clear();
		std::scoped_lock l(g_lock);
		g_streamDead.clear();
		g_streamKnown.clear();  // (the new run's dead flags are news again)
		if (newrun::On()) {
			g_applied.clear();  // (r1097: one saw dead for the old run would keep its real death in this one from being told)
		}
		if (n) {
			logger::info("deathrelay: a new run of the server: {} death(s) held from the old run forgotten", n);
		}
		// (DeathLedgerOwns, mq-run round 103) the deaths watched here were the old run's word too: a fresh server has none of them, and the
		// watch killed the scene's live wolves again 6 s into the new run (batch-1129-0809 combat-continuity-ends)
		++g_run;
		if (gates::Get().deathLedgerOwns && !g_watch.empty()) {
			logger::info("deathrelay: a new run of the server: {} death(s) watched from the old run forgotten (not killed again)", g_watch.size());
			g_forgot += static_cast<std::uint32_t>(g_watch.size());
			g_watch.clear();
		}
	}

	void Alive(RE::FormID a_wire)
	{
		if (!gates::Get().deathLedgerOwns) {
			return;
		}
		g_held.Erase(sk::net::delivery::FactKey("dead", a_wire));
		Unwatch(a_wire, "the ledger says alive");
	}

	void Update()
	{
		if (!(gates::Get().deathRelay || gates::Get().statePipe) || net::MyId() == 0 || !RE::PlayerCharacter::GetSingleton()) {
			return;
		}
		const auto                    now = Clock::now();
		const double                  secs = Seconds();
		std::deque<sk::net::ModEvent> in;
		std::deque<RE::FormID>        out, stream;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
			out.swap(g_toSend);
			stream.swap(g_streamDead);
		}
		for (const auto& m : in) {
			const auto wire = static_cast<RE::FormID>(std::strtoul(m.payload.c_str(), nullptr, 16));
			const auto key = sk::net::delivery::FactKey("dead", wire);
			if (m.name == "alive") {
				g_held.Erase(key);  // retracted before it could be applied
				Unwatch(wire, "an alive word");
				continue;
			}
			g_held.Put(key, m.sender, { m.tick, m.seq }, 0.0, secs + kKeepSeconds, wire);
		}
		for (const auto wire : stream) {  // the authority's snapshot says dead: the same fact, by the stream (held the same way)
			if (auto* a = Find(wire); !a || !a->IsDead()) {
				++g_fromStream;
				g_held.Put(sk::net::delivery::FactKey("dead", wire), 0, {}, 0.0, secs + kKeepSeconds, wire);
			}
		}
		std::deque<RE::FormID> later;  // over the rate: told next frame, not dropped
		for (const auto wire : out) {
			while (!g_rate.empty() && now - g_rate.front() > std::chrono::seconds(1)) {
				g_rate.pop_front();
			}
			if (g_rate.size() >= kMaxPerSecond) {
				later.push_back(wire);
				continue;
			}
			g_rate.push_back(now);
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), "dead", std::format("{:08X}", wire) };
			net::SendReliable(sk::net::Encode(m));
			++g_sent;
			logger::info("deathrelay: {:08X} died here: told the others", wire);
		}
		if (!later.empty()) {
			std::scoped_lock l(g_lock);
			g_toSend.insert(g_toSend.begin(), later.begin(), later.end());
		}
		// deaths waiting for their actor (not in this game's memory yet): tried when held, then every 0.5 s, a few per frame. With the state
		// pipeline carrying deaths, only while its ledger is this connection's: a held death of a restarted server's old run was applied the
		// frame the games joined it, before its first word forgot that run (batch-1119-2124 combat-continuity-ends: a wolf dead again in the
		// new run, told to it as a new death, dead at every later scene's start)
		// (DeadStayDead) a death applied here that came undone while loaded (an engine call that set its life state: the restraint did,
		// PuppetRules.h RestrainKeepsLife) is applied again, logged; only inside the watch's window, a bounded number of times
		for (auto it = g_watch.begin(); it != g_watch.end();) {
			auto& w = it->second;
			if (secs - w.word > shieldkin::puppet::kDeathWatch || w.tries >= shieldkin::puppet::kDeathWatchTries) {
				it = g_watch.erase(it);
				continue;
			}
			if (gates::Get().deathLedgerOwns) {
				// (mq-run round 103) the server's ledger, not this game's memory: a death the server no longer has is not killed again
				const bool owns = statepipe::Owns(sk::net::state::Cls::kDeath);
				const auto r = shieldkin::puppet::RememberedDeath(w.run == g_run, false, owns, owns && statepipe::LedgerLive(),
					owns ? statepipe::LedgerValue(sk::net::state::Cls::kDeath, it->first) : shieldkin::puppet::kLedgerNone);
				if (r == shieldkin::puppet::Remembered::kGone) {
					++g_forgot;
					logger::info("deathrelay: {:08X}: the server's ledger has no death for it now: the watch here ends, not killed again", it->first);
					it = g_watch.erase(it);
					continue;
				}
				if (r == shieldkin::puppet::Remembered::kWait) {
					++it;
					continue;
				}
			}
			auto*       a = Find(it->first);
			const auto* st = a && !a->IsDeleted() ? a->AsActorState() : nullptr;
			const int   life = st ? static_cast<int>(st->GetLifeState()) : -1;
			if (st && shieldkin::puppet::DeathRewatch(a->Is3DLoaded(), life, secs - w.word, secs - w.tried, w.tries)) {
				w.tried = secs, ++w.tries, ++g_rekilled;
				logger::warn("deathrelay: {} ({:08X}) came back to life here {:.1f} s after its death was applied (life state {}, the restraint's): killed again (DeadStayDead, try {})",
					a->GetName(), a->GetFormID(), secs - w.word, life, w.tries);
				Apply(it->first, a);
			}
			++it;
		}
		if (statepipe::Owns(sk::net::state::Cls::kDeath) && !statepipe::LedgerLive()) {
			return;
		}
		g_held.Drain(1.0, secs, kApplyBudget, [secs](std::uint64_t, RE::FormID& a_wire) {
			auto* a = Find(a_wire);
			if (!a) {
				unresolved::Ref("state set death", a_wire, unresolved::kAnyActor, "held, killed once it is here", true);
			}
			if (!a || a->IsDeleted()) {
				return sk::net::delivery::Try::kWait;
			}
			Apply(a_wire, a);
			WatchDeath(a_wire, secs);
			return sk::net::delivery::Try::kApplied;
		});
	}

	std::string Summary()
	{
		const auto& h = g_held.Stats();
		return std::format("deaths told {}, applied loaded {} unloaded {}, already dead {}; held {} now ({} waited, {} expired, {} evicted); {} from the stream's dead flag; "
		                   "{} came back to life and were killed again; {} remembered deaths the server no longer had forgotten",
			g_sent, g_applyLoaded, g_applyUnloaded, g_already, g_held.Size(), h.waited, h.expired, h.evicted, g_fromStream, g_rekilled, g_forgot);
	}
}
