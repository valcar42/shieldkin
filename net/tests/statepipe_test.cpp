// The state-change pipeline's engine-free core (sk/net/StatePipe.h; docs/design/state-pipeline.md). Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/StatePipe.h"

#include <cassert>
#include <cstdio>
#include <deque>
#include <initializer_list>

using namespace sk::net::state;

namespace
{
	int g_n = 0;
	void ok(const char* a_what)
	{
		++g_n;
		std::printf("  ok  %s\n", a_what);
	}

	Causer Me() { return { CauserKind::kMyPlayer, true, 0x14 }; }
	Causer Body() { return { CauserKind::kAvatar, false, 0xFF000801 }; }
	Causer Npc(bool a_here) { return { CauserKind::kActor, a_here, 0x0001A66B }; }
	Causer None() { return {}; }

	Set S(Cls a_c, std::uint32_t a_subj, int a_v, std::uint16_t a_by, std::uint32_t a_oseq, std::uint64_t a_sseq, std::uint32_t a_epoch = 7)
	{
		return Set{ a_c, a_subj, a_v, Cause::kPlayer, 0, a_by, a_oseq, a_sseq, a_epoch };
	}

	void ServerEnableEcho()
	{
		// 47ff6061, attached for over a minute. After on then off, a delayed local script lights the stone again.
		constexpr auto c = Cls::kEnable;
		constexpr std::uint32_t lamp = 0x717CF;
		auto on = S(c, lamp, 1, 0, 0, 1);
		on.cause = Cause::kAuthority;
		auto off = on;
		off.sseq = 2;
		off.value = 0;
		for (int id = 1; id <= 3; ++id) {
			Mirror m;
			m.OnReady(7);
			m.Loaded(c, lamp, 1.0);
			assert(m.OnSet(on, id) == 1);
			m.Showing(c, lamp, 1, 52.935);
			assert(m.OnSet(off, id) == 0);
			m.Showing(c, lamp, 0, 54.216);
			assert(!m.OnSet(on, id));  // late earlier packet
			assert(!m.Observe(c, lamp, 1, None(), 1, 1, 56.060));
			assert(m.Ledger(c, lamp) == 0 && !m.Pending(c, lamp));
			assert(m.HoldServerEnable(lamp, 0, 56.060));
			assert(!m.HoldServerEnable(lamp, 1, 56.060));
			assert(!m.HoldServerEnable(lamp, 0, 58.3));
			assert(!m.HoldServerEnable(0x717CD, 0, 56.060));
			// A newer report, a disconnect, another instance or a restarted ledger must never inherit that hold.
			auto pending = m;
			assert(pending.Observe(c, lamp, 1, Me(), 1, 1, 56.1));
			assert(!pending.HoldServerEnable(lamp, 0, 56.2));
			auto guest = m;
			auto other = on;
			other.scope = kParty | 2;
			other.sseq = 3;
			assert(!guest.OnSet(other, id));
			assert(guest.HoldServerEnable(lamp, 0, 56.1));
			auto own = S(c, lamp, 0, id, 9, 4);
			assert(guest.OnSet(own, id) == 0);
			assert(!guest.HoldServerEnable(lamp, 0, 56.1));
			m.OnConnectionLost();
			assert(!m.HoldServerEnable(lamp, 0, 56.1));
			m.OnReady(8);
			assert(!m.HoldServerEnable(lamp, 0, 56.2));
		}
		ok("a late local enable echo is suppressed and corrected while the server owns the live value");
	}

	void ServerEnableKeep()
	{
		// (r902) probe-r880-rack-enable-hold, batch-1221-0546: the server's scripts enabled rack 000A0D67 (told 05:48:15 in Bjorn's game), the
		// game's own WeaponRack script disabled it 24 s later. Within kApplyEcho only, the hold had long ended: the undo waited for the 1 Hz
		// poll and the server's refusal (1.61 s wrong). Kept (ServerEnableHoldKeep), it is held as long as the server's value stands.
		constexpr auto          c = Cls::kEnable;
		constexpr std::uint32_t rack = 0xA0D67;
		auto                    on = S(c, rack, 1, 0, 0, 1);
		on.cause = Cause::kAuthority;
		Mirror m;
		m.OnReady(7);
		m.Loaded(c, rack, 1.0);
		assert(m.OnSet(on, 2) == 1);
		m.Showing(c, rack, 1, 15.1);
		assert(!m.HoldServerEnable(rack, 1, 39.2));       // the fault: the echo window (4 s) is long past
		assert(m.HoldServerEnable(rack, 1, 39.2, true));  // the fix: held while the server's value stands
		assert(!m.HoldServerEnable(rack, 0, 39.2, true));  // never the other value
		// a newer own report, a lost connection or a value from a player (not the server's scripts) never keeps it
		auto pending = m;
		assert(pending.Observe(c, rack, 0, Me(), 1, 1, 39.3));
		assert(!pending.HoldServerEnable(rack, 1, 39.4, true));
		auto player = S(c, rack, 0, 3, 9, 2);
		Mirror p;
		p.OnReady(7);
		p.Loaded(c, rack, 1.0);
		p.OnSet(player, 2);
		p.Showing(c, rack, 0, 15.1);
		assert(!p.HoldServerEnable(rack, 0, 39.2, true));
		m.OnConnectionLost();
		assert(!m.HoldServerEnable(rack, 1, 39.5, true));
		ok("a server-script enable is held for as long as it stands, not only kApplyEcho (r902, the cellar racks)");
	}

	void Attributes()
	{
		assert(Attribute(Cls::kDoor, Me()).report);
		assert(!Attribute(Cls::kDoor, Body()).report);
		assert(Attribute(Cls::kDoor, Npc(true)).report && Attribute(Cls::kDoor, Npc(true)).cause == Cause::kNpc);
		assert(!Attribute(Cls::kDoor, Npc(false)).report);
		assert(Attribute(Cls::kDoor, None()).report && Attribute(Cls::kDoor, None()).cause == Cause::kScript);
		ok("attribution: our player, an actor we simulate, and every causer-less change we see are ours to tell (no cell owner); bodies and replicas never");
		// the baseline the pipeline replaces: an NPC simulated in a game that is not the host's was never told (qMQ301b)
		assert(!AttributeLegacy(Cls::kDoor, Npc(true), false).report && AttributeLegacy(Cls::kDoor, Npc(true), true).report);
		assert(!AttributeLegacy(Cls::kDoor, None(), true).report);
		ok("legacy rule (baseline): a non-host game's NPC and every causer-less change were lost");
	}

	// (r1050) nav-helgen-party-gate, 26 Dec, Freya's looks (her clock; the server's is 14.555 s behind it)
	void Stamps()
	{
		ShownTimes t;
		const auto k = Key(Cls::kEnable, 0xFD00007C);
		auto       look = [&](ShownTimes::Value a_v, double a_at) { t.Look(Cls::kEnable, 0xFD00007C, a_v, a_at); };
		look(0, 46.864);
		assert(t.Stamp(k, 46.864, 32.309) == " ~enable:FD00007C@32.309,-,-,-");
		assert(t.Changed() < 0);
		look(1, 46.911);
		assert(t.Changed() == 46.911);  // (after the digest of 46.864: the next one goes at once)
		assert(t.Says(k, 0, 46.911) && t.Stamp(k, 46.911, 32.356) == " ~enable:FD00007C@32.356,32.309,0,32.309");
		look(0, 47.118);
		look(0, 48.910);
		assert(t.Says(k, 0, 48.910) && t.Stamp(k, 48.910, 34.355) == " ~enable:FD00007C@32.563,32.356,1,32.356");
		assert(!t.Says(k, 0, 80.0) && t.Says(k, 1, 80.0));  // (the ledger's for long: no news; not the ledger's: said however old)
		look(std::nullopt, 81.0);
		assert(!t.Says(k, 1, 81.0));  // (not loaded here: nothing it shows)
		look(ShownTimes::kNobody, 82.0);
		look(1, 83.0);
		assert(t.Stamp(k, 83.0, 100.0) == " ~enable:FD00007C@100.000,99.000,x,99.000");
		assert(t.Stamp(k, 84.0, 110.0, 5.0) == " ~enable:FD00007C@105.000,100.000,x,100.000");  // (a fast run's clock)
		t.Forget();
		assert(!t.Says(k, 0, 84.0) && t.Stamp(k, 84.0, 1.0).empty());
		ok("stamps: an answer says since when it is so, and when it was last otherwise, on the server's clock; a loading screen starts afresh");
	}

	void Digests()
	{
		// the same bytes as statepipe.rs cell_digest (its test pins the same number): order-free input, canonical order inside
		const auto d = Digest({ { Cls::kDoor, 0xE3A79, 1 }, { Cls::kDeath, 0xF8245, 1 } });
		assert(d.first == 2 && d.second == 0xD6EE61C6F74F8AE1ull);
		assert(Digest({}).second == kFnvOffset);
		// the ack: the highest sequence number applied, cumulative, reset by a new run of the server
		Mirror m;
		m.OnReady(7);
		m.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 40), 1);
		m.OnSet(S(Cls::kDoor, 0xD01, 1, 2, 3, 41), 1);
		m.OnUnset({ Cls::kDoor, 0xD00, 42, 7 });
		assert(m.Acked() == 42 && m.ServerEpoch() == 7);
		m.OnSet(S(Cls::kDoor, 0xD01, 0, 2, 4, 3, 8), 1);
		assert(m.Acked() == 3 && m.ServerEpoch() == 8);
		ok("digests: the server's canonical hash; the ack is the highest fact applied, per run of the server");
	}

	void Codec()
	{
		const Change c{ Cls::kDoor, 0x000E3A79, 1, Cause::kNpc, 0x0001A66B, 0x3C, 0x000133C6, 42 };
		const auto   d = DecodeChange(Encode(c));
		assert(d && d->cls == Cls::kDoor && d->subject == 0x000E3A79 && d->value == 1 && d->cause == Cause::kNpc && d->causer == 0x0001A66B && d->space == 0x3C &&
			   d->cell == 0x000133C6 && d->oseq == 42);
		const Set s{ Cls::kDeath, 0x00043788, 1, Cause::kScript, 0, 3, 9, 1234567890123ull, 0xABCDEF01 };
		const auto t = DecodeSet(Encode(s));
		assert(t && t->cls == Cls::kDeath && t->by == 3 && t->oseq == 9 && t->sseq == 1234567890123ull && t->epoch == 0xABCDEF01);
		assert(!DecodeChange("door 0 1 p 0 0 0 1"));     // no subject
		assert(!DecodeChange("dor 1 1 p 0 0 0 1"));       // no such class
		assert(!DecodeChange("door 1 1 x 0 0 0 1"));      // no such cause
		assert(!DecodeSet("door 1 1 p 0 1 2"));           // short
		const auto dn = DecodeDeny("lock 0000ABCD 17 hold");
		assert(dn && dn->cls == Cls::kLock && dn->oseq == 17 && dn->why == "hold");
		Change sc = c;
		sc.scope = kInstance | 2;
		assert(DecodeChange(Encode(sc))->scope == (kInstance | 2) && DecodeChange(Encode(c))->scope == kShared);
		Mirror m;
		Set    other{ Cls::kDoor, 0xD00, 1, Cause::kPlayer, 0, 2, 1, 1, 7, kInstance | 2 };
		assert(!m.OnSet(other, 1) && m.Stats().otherScope == 1 && !m.Ledger(Cls::kDoor, 0xD00));
		ok("codec: chg/set/deny round trip; malformed payloads refused; a fact of another scope (a home instance) is not applied");
	}

	void ReportOnce()
	{
		Mirror m;
		m.OnReady(7);
		const char* why = nullptr;
		auto        c = m.Observe(Cls::kDoor, 0xD00, 1, Me(), 0x3C, 0x10, 1.0, &why);
		assert(c && c->cause == Cause::kPlayer);
		assert(!m.Observe(Cls::kDoor, 0xD00, 1, Me(), 0x3C, 0x10, 1.1));  // the same state again: not news
		assert(m.OnSet(S(Cls::kDoor, 0xD00, 1, 1, c->oseq, 1), 1) == 1);         // our echo: kept
		assert(m.Stats().kept == 1 && !m.Pending(Cls::kDoor, 0xD00));
		assert(!m.Observe(Cls::kDoor, 0xD00, 1, None(), 0x3C, 0x10, 2.0));  // the engine's own event when it is set: an echo
		ok("report once: our change is reported once; its echo and the engine's event for it are not news");
	}

	void ReceiverApplies()
	{
		Mirror n;
		n.OnReady(7);
		assert(n.OnSet(S(Cls::kDoor, 0xD01, 1, 2, 5, 2), 1) == 1);
		assert(!n.OnSet(S(Cls::kDoor, 0xD01, 0, 3, 6, 1), 1));  // an older one arriving late (reordered): stale
		assert(n.Stats().stale == 1 && n.Ledger(Cls::kDoor, 0xD01) == 1);
		assert(n.OnSet(S(Cls::kDoor, 0xD01, 1, 2, 5, 2), 1) == 1);  // the same one again (a resume's replay): idempotent
		ok("receiver: applies the server's sets in its order; an older set is stale; a repeat is harmless");
	}

	void RaceTwoPlayers()
	{
		// Bjorn (2) and Freya (3) open a shut door at one moment; the host's game (1) watches.
		Mirror B, F, H;
		for (auto* m : { &B, &F, &H }) {
			m->OnReady(7);
			m->OnSet(S(Cls::kDoor, 0xD02, 0, 0, 0, 9), 0);
		}
		auto b1 = B.Observe(Cls::kDoor, 0xD02, 1, Me(), 1, 1, 5.0);  // both open at once
		auto f1 = F.Observe(Cls::kDoor, 0xD02, 1, Me(), 1, 1, 5.0);
		assert(b1 && f1);
		// server: Bjorn's first (kept, sseq 10), Freya's a duplicate (deny dup + the ledger)
		const Set s10 = S(Cls::kDoor, 0xD02, 1, 2, b1->oseq, 10);
		assert(B.OnSet(s10, 2) == 1 && F.OnSet(s10, 3) == std::nullopt && H.OnSet(s10, 1) == 1);  // Freya's own is in flight: deferred
		assert(F.OnDeny({ Cls::kDoor, 0xD02, f1->oseq, "dup" }) == 1);
		assert(B.Ledger(Cls::kDoor, 0xD02) == 1 && F.Ledger(Cls::kDoor, 0xD02) == 1 && H.Ledger(Cls::kDoor, 0xD02) == 1);
		ok("race (same value): one change kept, the other a duplicate; every game ends open, nothing applied twice");

		// Opposite values at once: Bjorn shuts, Freya ... the server takes Bjorn's (sseq 11) then Freya's open (sseq 12).
		auto b2 = B.Observe(Cls::kDoor, 0xD02, 0, Me(), 1, 1, 6.0);
		assert(b2);
		auto f2 = F.Observe(Cls::kDoor, 0xD02, 0, Me(), 1, 1, 6.0);  // Freya shuts too in her game ...
		assert(f2);
		auto f3 = F.Observe(Cls::kDoor, 0xD02, 1, Me(), 1, 1, 6.1);  // ... and opens it again before any answer
		assert(f3);
		const Set s11 = S(Cls::kDoor, 0xD02, 0, 2, b2->oseq, 11);
		const Set s12 = S(Cls::kDoor, 0xD02, 1, 3, f3->oseq, 12);  // (f2 was a duplicate of s11 at the server: denied)
		assert(B.OnSet(s11, 2) == 0 && H.OnSet(s11, 1) == 0 && !F.OnSet(s11, 3));
		assert(!F.OnDeny({ Cls::kDoor, 0xD02, f2->oseq, "dup" }));  // an older own change: our newer one is still in flight
		assert(B.OnSet(s12, 2) == 1 && H.OnSet(s12, 1) == 1 && F.OnSet(s12, 3) == 1);
		assert(B.Ledger(Cls::kDoor, 0xD02) == 1 && F.Ledger(Cls::kDoor, 0xD02) == 1 && H.Ledger(Cls::kDoor, 0xD02) == 1 && !F.Pending(Cls::kDoor, 0xD02));
		ok("race (opposite values): every game ends with the server's last; the in-flight game never flickers to a state it then leaves");
	}

	void DenyAndTimeout()
	{
		Mirror m;
		m.OnReady(7);
		m.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 5), 1);  // a player opened it
		auto c = m.Observe(Cls::kDoor, 0xD00, 0, Npc(true), 1, 1, 10.0);  // our NPC shuts it within the hold
		assert(c && c->cause == Cause::kNpc);
		assert(m.OnDeny({ Cls::kDoor, 0xD00, c->oseq, "hold" }) == 1);  // undone to the player's state
		auto d = m.Observe(Cls::kDoor, 0xD00, 0, Me(), 1, 1, 11.0);
		assert(d);
		assert(m.Expire(12.0).empty());
		const auto r = m.Expire(14.1);  // no answer in kTimeout: undone to the ledger
		assert(r.size() == 1 && r[0].value == 1 && m.Stats().timedOut == 1);
		ok("deny and silence: a refused change and an unanswered one are undone to the ledger");
	}

	// (r1002) r998's finding: the same claim made again after its answer gets the verdict alone (the server's r918), and the four classes a
	// game does not show at once had nothing pending to undo.
	void RepeatedClaimPutBack()
	{
		constexpr std::int32_t kClaim = 0x7F000001;
		for (const Cls c : { Cls::kTarget, Cls::kFurn, Cls::kEquip, Cls::kHostile }) {
			for (const bool on : { true, false }) {
				Mirror m;
				m.denyPutsBack = on;
				m.OnReady(7);
				m.OnSet(S(c, 0x10DE2A, 0, 0, 0, 5), 1);
				std::int32_t engine = 0;
				const auto   claim = [&](double a_t, bool a_set) {
					engine = kClaim;
					const auto ch = m.Observe(c, 0x10DE2A, engine, Npc(true), 1, 1, a_t);
					assert(ch);
					if (const auto v = m.OnDeny({ c, 0x10DE2A, ch->oseq, "server-combat" })) {
						engine = *v;
					}
					if (a_set) {  // (the first refusal: the server's value beside the verdict)
						if (const auto v = m.OnSet(S(c, 0x10DE2A, 0, 0, 0, 5), 1)) {
							engine = *v;
						}
					}
				};
				claim(20.0, true);
				assert(engine == 0);
				claim(30.0, false);  // again, after the answer
				assert(engine == (on ? 0 : kClaim));
				if (on) {
					claim(40.0, false);  // and again: still news, still put back
					assert(engine == 0);
				}
			}
		}
		// a verdict on an older claim, with no fact here, or on a class that is not an actor's own state: nothing to put back
		Mirror m;
		m.OnReady(7);
		const auto a = m.Observe(Cls::kFurn, 0x1, 0x77, Npc(true), 1, 1, 20.0);
		assert(a && !m.OnDeny({ Cls::kFurn, 0x1, a->oseq, "server-npc" }));
		m.OnSet(S(Cls::kFurn, 0x1, 0, 0, 0, 5), 1);
		const auto b = m.Observe(Cls::kFurn, 0x1, 0x77, Npc(true), 1, 1, 21.0);
		assert(b && !m.OnDeny({ Cls::kFurn, 0x1, a->oseq, "server-npc" }));
		// `enable` is shown at once, so its bare verdict was always undone: class P is not this
		m.OnSet(S(Cls::kEnable, 0x2, 0, 0, 0, 6), 1);
		const auto e = m.Observe(Cls::kEnable, 0x2, 1, None(), 1, 1, 22.0);
		assert(e && m.OnDeny({ Cls::kEnable, 0x2, e->oseq, "world" }) == 0);
		const auto e2 = m.Observe(Cls::kEnable, 0x2, 1, None(), 1, 1, 30.0);
		assert(e2 && m.OnDeny({ Cls::kEnable, 0x2, e2->oseq, "world" }) == 0);
		ok("a claim repeated after its answer gets the verdict alone: the ledger's value is put back (target, furn, equip, hostile; enable always was)");
	}

	void LedgerBeatsSave()
	{
		// The door was opened while this game was away. It comes back with a save that has it shut.
		Mirror m;
		assert(!m.Observe(Cls::kDoor, 0xD00, 0, None(), 1, 1, 0.5));  // its cell's script shuts it before the replay: not believed
		assert(m.Stats().notReady == 1);
		m.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 5), 1);  // the join replay
		m.OnReady(7);
		assert(m.Loaded(Cls::kDoor, 0xD00, 10.0) == 1);  // loads shut (the save): the ledger's open is shown
		assert(!m.Observe(Cls::kDoor, 0xD00, 0, None(), 1, 1, 11.0));  // its OnLoad script shuts it: settling, not news
		assert(m.Stats().settling == 1);
		auto c = m.Observe(Cls::kDoor, 0xD00, 0, None(), 1, 1, 14.0);  // a script long after the load: news
		assert(c && c->cause == Cause::kScript);
		auto p = Mirror();
		p.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 5), 1);
		p.OnReady(7);
		p.Loaded(Cls::kDoor, 0xD00, 10.0);
		assert(p.Observe(Cls::kDoor, 0xD00, 0, Me(), 1, 1, 10.5));  // our player's use right after the load is always news
		ok("ledger > save: before the replay and right after a load, causer-less changes are the save's, not news; a player's use always is");
	}

	// (r843) batch-1218-1726: the party's gate is shut (fact 1036); another player's body, walked by the host's engine, opens it there alone
	void ABodysDoorIsPutBack()
	{
		constexpr std::uint32_t gate = 0x3FAFB;
		Mirror m;
		m.OnReady(7, 0.0);
		m.OnSet(S(Cls::kDoor, gate, 0, 0, 0, 1036), 3);
		const char* why = "";
		assert(!m.Observe(Cls::kDoor, gate, 1, Body(), 0x3C, 0x96CC, 100.0, &why) && m.Ledger(Cls::kDoor, gate) == 0);  // (not told, rightly)
		assert(!PuppetDrift(Cls::kDoor, Body(), false));                                                                  // the switch off: left open
		assert(PuppetDrift(Cls::kDoor, Body(), true) && PuppetDrift(Cls::kLock, Body(), true));                          // on: put back
		assert(PuppetDrift(Cls::kDoor, Npc(false), false) && PuppetDrift(Cls::kDoor, Npc(false), true));                 // a replica: either way
		for (const bool on : { false, true }) {  // what is told is never drift, nor a class that is not a door's or a lock's
			assert(!PuppetDrift(Cls::kDoor, Me(), on) && !PuppetDrift(Cls::kDoor, Npc(true), on) && !PuppetDrift(Cls::kDoor, None(), on) && !PuppetDrift(Cls::kEnable, Body(), on));
		}
		// the body's player opened it: their game's fact is the ledger's inside the grace, and that is what the put-back shows
		m.OnSet(S(Cls::kDoor, gate, 1, 2, 9, 1037), 3);
		assert(m.Ledger(Cls::kDoor, gate) == 1);
		assert(RefuseDoorUse(true, true) && !RefuseDoorUse(true, false) && !RefuseDoorUse(false, true));
		ok("a door another player's body opened in this game alone is drift, put back to the ledger's (BodyDoorPutBack); its use is refused (BodyUsesNoDoor)");
	}

	// (r1045) nav-helgen-keep, build 467, one game: the set-up's own open is refused and put back, then a mate's body opens the door; and the
	// same on a door the ledger has no value of. Nothing the watching game does tells the server.
	void AnUntoldDoorIsAlwaysPutBack()
	{
		constexpr std::uint32_t door = 0xF8239;
		constexpr auto          D = Cls::kDoor;
		Mirror                  m;
		m.OnReady(7, 0.0);
		const auto back = [&](const Causer& a_by, std::int32_t a_v, bool a_bodies, bool a_whole, Cls a_c = Cls::kDoor) {  // (gcc: a default argument may not name a local)
			return NotToldPutBack(a_c, a_by, a_v, m.Ledger(a_c, door), m.Live(), m.Pending(a_c, door), a_bodies, a_whole);
		};
		// no value in the ledger: back to what it was before the puppet, only with DoorPutBackWhole
		assert(!m.Observe(D, door, 1, Body(), 1, 1, 5.0));
		assert(back(Body(), 1, true, true) == 0 && back(Body(), 0, true, true) == 1 && back(Npc(false), 1, true, true) == 0);
		assert(back(Body(), 1, true, true, Cls::kLock) == 0);
		assert(!back(Body(), 1, true, false) && !back(Body(), 1, false, true) && !back(Npc(false), 1, true, false));  // (each switch off: it stays)
		assert(!back(Me(), 1, true, true) && !back(None(), 1, true, true) && !back(Body(), 1, true, true, Cls::kEnable));
		m.Showing(D, door, 0, 5.75);
		assert(!m.Observe(D, door, 0, None(), 1, 1, 6.7));  // our own put-back's echo is not told
		// a player here really uses it: told, and nothing is put back over it while its answer is on its way
		auto own = m.Observe(D, door, 1, Me(), 1, 1, 12.0);
		assert(own && own->cause == Cause::kPlayer && !back(Body(), 1, true, true));
		// the server has it shut (the refused set-up): the scene's second opening
		m.OnSet(S(D, door, 0, 0, 0, 279), 1);
		(void)m.OnDeny(Deny{ D, door, own->oseq, "unprompted" });
		assert(m.Ledger(D, door) == 0 && !m.Pending(D, door));
		assert(!m.Observe(D, door, 1, Body(), 1, 1, 56.4));
		assert(back(Body(), 1, true, true) == 0 && back(Body(), 1, true, false) == 0 && !back(Body(), 1, false, true) && !back(Body(), 0, true, true));
		// a causer-less echo of an older word while the ledger says otherwise
		assert(back(None(), 1, true, true) == 0 && !back(None(), 1, true, false) && !back(None(), 0, true, true) && !back(None(), 1, true, true, Cls::kLock));
		m.OnConnectionLost();
		assert(!back(None(), 1, true, true));  // (no live ledger: the next join's replay shows it)
		// a refused press is no use of the door: our player's own use, and the lock picked by it, stay our player's
		assert(!UseCounts(true, Body(), true) && UseCounts(true, Body(), false) && UseCounts(false, Body(), true) && UseCounts(true, Me(), true) && UseCounts(true, Npc(false), true));
		ok("a door change nobody tells is put back, with or without a ledger value (DoorPutBackWhole); a refused press is no use (BodyUsesNoDoor)");
	}

	// (r1045) walk-short, build 467, gate 000A8987: the server's times, in one game whose engine never finishes a far door's swing. The loop is the
	// client's ApplyWants for a door (WantDue, SwingStalled). Returns the longest the screen showed other than the ledger.
	double FarGate(bool a_on, bool a_stalls, int* a_cuts)
	{
		struct { double at; int v; } facts[] = { { 0.0, 1 }, { 1.05, 0 }, { 2.83, 1 }, { 4.05, 0 }, { 29.4, 1 }, { 30.9, 0 } };
		int    state = 0;  // what the engine heads to; `settled` when its swing is over
		bool   settled = true;
		double swingAt = 0.0, tried = 0.0, movingAt = 0.0, wrongFrom = -1.0, worst = 0.0;
		int    want = -1, tries = 0, moving = -1;
		std::size_t next = 0;
		for (double t = 0.0; t < 40.0; t += 1.0 / 60.0) {
			if (next < std::size(facts) && t >= facts[next].at) {
				want = facts[next++].v, tries = 0, tried = 0.0;
			}
			if (!settled && !a_stalls && t - swingAt >= 1.0) {
				settled = true;
			}
			if (settled) {
				moving = -1;
			} else if (moving != state) {
				moving = state, movingAt = t;
			}
			const bool stalled = moving >= 0 && SwingStalled(a_on, settled, state == want, t - movingAt);
			if (state != want && (settled || stalled) && WantDue(t, tried, tries)) {
				tried = t, ++tries, state = want, swingAt = t;
				*a_cuts += stalled;
				settled = stalled;  // (snapped over a stalled swing; else it swings)
			}
			if (state != want) {
				wrongFrom = wrongFrom < 0.0 ? t : wrongFrom;
				worst = (std::max)(worst, t - wrongFrom);
			} else {
				wrongFrom = -1.0;
			}
		}
		return worst;
	}
	// (r1126) 000938F9 on Freya's and Bjorn's screens (section 00-mq101-368-380, build 475e): told shut at 9.0, the swing stands still; the ledger's
	// first word of it, open, comes at 20.05 and is taken back at 21.07. How long after the word the screen takes it (-1: never).
	double FirstWordOfAStalledDoor(bool a_on, bool a_toldOpen)
	{
		double movingAt = -1.0;
		for (double t = 20.05; t < 21.07; t += 1.0 / 60.0) {
			if (movingAt < 0.0) {
				movingAt = SwingFrom(a_on, false, a_toldOpen, 20.05 - 9.0, t);
			}
			if (SwingStalled(true, false, false, t - movingAt)) {
				return t - 20.05;
			}
		}
		return -1.0;
	}
	void ASwingThatStoodStillBeforeTheFirstWordIsStalledAtOnce()
	{
		assert(FirstWordOfAStalledDoor(false, false) < 0.0);
		assert(FirstWordOfAStalledDoor(true, false) == 0.0);
		assert(FirstWordOfAStalledDoor(true, true) < 0.0);  // (told the other way: this swing is another one, it gets its 1.5 s)
		assert(SwingFrom(true, false, std::nullopt, 0.0, 5.0) == 5.0 && SwingFrom(true, false, false, 0.4, 5.0) == 4.6);
		ok("a door whose swing stood still before the ledger's first word of it takes that word at once (DoorSwingSince)");
	}

	// (r1126) gate 000AA79F, 06:54:47: the story's "open" waits on a swing that stands still, the server shuts the gate. The loop is Doors.cpp Apply, the
	// command queue (its SetOpen comes back as WantOpen) and ApplyWants, each frame. Returns how often the gate was opened after the server shut it;
	// a_ledger false: the server holds no value and the gate never takes the command (how often is it tried in 60 s?).
	int ReopenedAfterTheShut(bool a_on, bool a_ledger)
	{
		struct Word { double at; int tries; double tried; bool parked; };
		std::optional<Word> word = Word{ 0.0, 0, -100.0, false };  // "open", waiting
		bool   open = a_ledger, queued = false;
		int    opened = 0;
		double wrongSince = -1.0;
		for (double t = 35.0; t < 95.0; t += 1.0 / 40.0) {
			const int ledger = a_ledger ? 0 : -1;
			// Doors.cpp Apply
			if (word && !StoryWantStands(a_on, 1, ledger)) {
				word.reset();
			}
			if (word && open && wrongSince >= 0.0 && t - wrongSince >= 1.0) {
				word.reset();  // (its swing over: as told)
			} else if (word && !word->parked && !open && t - word->at >= 1.5 && t - word->tried >= 2.5 * (1 << (std::min)(word->tries, 3))) {
				if (++word->tries > 8) {
					word->parked = true;
				} else {
					word->tried = t, queued = true;
				}
			}
			// the queue: SetOpen(true), caught as the story's (Quests.cpp, WantOpen)
			if (queued) {
				queued = false, ++opened, open = a_ledger;
				if (StoryWantIsNew(a_on, word.has_value(), word && word->parked)) {
					word = Word{ t, 0, -100.0, false };
				}
			}
			// StatePipe.cpp ApplyWants: the ledger's 0 is put back
			if (a_ledger && open) {
				wrongSince = wrongSince < 0.0 ? t : wrongSince;
				if (t - wrongSince >= 0.1) {
					open = false, wrongSince = -1.0;
				}
			}
		}
		return opened;
	}

	void AnOlderWordNeverUndoesTheServersFact()
	{
		assert(ReopenedAfterTheShut(false, true) > 20);  // (the switch off: opened again every 1.5 s, for ever)
		assert(ReopenedAfterTheShut(true, true) == 0);
		assert(ReopenedAfterTheShut(false, false) > 30 && ReopenedAfterTheShut(true, false) <= 8);  // (no fact of the server's: the tries count, 8 at most)
		assert(StoryWantStands(true, 1, 1) && StoryWantStands(true, 0, -1) && StoryWantStands(true, 2, 0) && !StoryWantStands(true, 0, 1));
		ok("the story's older word on a door never undoes the server's fact, and our own command for it does not file it anew (DoorLedgerWins)");
	}

	void AStalledSwingDoesNotHoldTheLedgerOff()
	{
		int cuts = 0;
		assert(FarGate(false, true, &cuts) > 25.0 && cuts == 0);  // (the switch off: the game PC's 25.6 s)
		assert(FarGate(true, true, &cuts) < kShowBudget && cuts > 0);
		cuts = 0;
		assert(FarGate(true, false, &cuts) < 0.1 && cuts == 0);  // (a door that swings as it should is never cut)
		assert(!SwingStalled(true, false, true, 60.0) && !SwingStalled(true, true, false, 60.0) && !SwingStalled(true, false, false, 1.0));
		ok("a far door whose swing stands still takes the server's next word within the budget (DoorStalledSwing); a normal swing is never cut");
	}

	// (r1095) rack 00035A4B on the host's screen, build 473: the ledger's 0 put on, and an older queued Enable run over it within the frame, before the
	// next look. The loop is ApplyWants for an enable. Returns how long the screen showed 1; a_undos: how many times something undoes it.
	double UndoneAtOnce(bool a_on, int a_undos, int* a_puts)
	{
		int    state = 1, tries = 0;
		bool   put = false;
		double tried = 0.0, undoneAt = 0.0, wrong = 0.0;
		for (double t = 1.0; t < 11.0; t += 1.0 / 40.0) {
			if (state == 0) {
				undoneAt = 0.0, tries = 0;
			} else {
				bool wait = false;
				if (put && tries == 0) {
					undoneAt = undoneAt == 0.0 ? t : undoneAt;
					wait = t - undoneAt < kPutBackGrace;
				}
				if (!wait && WantDue(t, tried, tries)) {
					tried = t, ++tries, put = true, state = 0, ++*a_puts;
					tries = TriesAfterPut(a_on, state == 0, tries);
					undoneAt = tries == 0 ? 0.0 : undoneAt;
					if (a_undos-- > 0) {
						state = 1;  // (the VM runs the queued call after our frame)
					}
				}
			}
			wrong += state ? 1.0 / 40.0 : 0.0;
		}
		return wrong;
	}
	void AnEnableUndoneBeforeItWasSeenIsPutBack()
	{
		int puts = 0;
		assert(UndoneAtOnce(false, 1, &puts) > 4.9 && puts == 2);  // (the switch off: the game PC's 3.69 s and more)
		puts = 0;
		assert(UndoneAtOnce(true, 1, &puts) < 0.5 && puts == 2);
		puts = 0;
		assert(UndoneAtOnce(true, 0, &puts) == 0.0 && puts == 1);
		puts = 0;
		(void)UndoneAtOnce(true, 1000, &puts);
		assert(puts > 10 && puts <= 41);  // (something that undoes it for ever: at most once a grace, never every frame)
		assert(TriesAfterPut(true, false, 2) == 2);  // (not shown yet: a command that has not taken, as before)
		// what the server last said of an enable, its own word only, on a live ledger
		Mirror m;
		m.OnReady(7, 5.0);
		assert(!m.ServerEnable(0x35A4B));
		assert(m.OnSet(Set{ Cls::kEnable, 0x35A4B, 1, Cause::kAuthority, 0, 0, 0, 32, 7 }, 1) == 1 && m.ServerEnable(0x35A4B) == 1);
		assert(m.OnSet(Set{ Cls::kEnable, 0x35A4B, 0, Cause::kAuthority, 0, 0, 0, 33, 7 }, 1) == 0 && m.ServerEnable(0x35A4B) == 0);
		m.OnSet(S(Cls::kEnable, 0x35A4C, 0, 2, 3, 34), 1);
		assert(!m.ServerEnable(0x35A4C));  // (another game's report)
		m.OnConnectionLost();
		assert(!m.ServerEnable(0x35A4B));
		ok("an enable put on and undone within the frame is put back after the grace, not after 5 s (EnablePutSeen)");
	}

	void SetupUndoPutsTheLedgerBack()
	{
		// (r744) batch-1214-0204 stall-mq105-10-travel, Bjorn: the rack 000ACD7F loaded enabled as the ledger has it ("applied ... (already so
		// here)"), its trigger's OnTriggerEnter disabled it 1.5 s later; Observe refused it (its cell's own setup) and nothing put the ledger's
		// back: 74 s wrong. The refused change is the ledger's to undo.
		constexpr std::uint32_t kRack = 0xACD7F;
		Mirror m;
		m.OnReady(7, 5.0);
		assert(m.OnSet(Set{ Cls::kEnable, kRack, 1, Cause::kAuthority, 0, 0, 0, 32, 7 }, 1) == 1);  // the server's sim enabled it
		assert(m.Loaded(Cls::kEnable, kRack, 10.0) == 1);                                            // the cell attaches: shown (already so)
		assert(!m.Observe(Cls::kEnable, kRack, 0, None(), 0x3C, 0xD74, 11.5));                        // the trigger disables it: not news
		assert(m.Stats().settling == 1);
		assert(m.SetupUndo(Cls::kEnable, kRack, 0, None(), 11.5) == 1);                               // ... and the ledger's 1 goes back on
		assert(!m.SetupUndo(Cls::kEnable, kRack, 1, None(), 11.5));                                   // (shows the ledger's: nothing to undo)
		// past the settle (kLoadSettle) the same change is news, told (and under world_strict the server's deny puts it back): no undo here
		assert(m.Observe(Cls::kEnable, kRack, 0, None(), 0x3C, 0xD74, 10.0 + kLoadSettle + 0.5));
		assert(!m.SetupUndo(Cls::kEnable, kRack, 0, None(), 10.0 + kLoadSettle + 0.5));
		// a causer's doing is never the setup's (told, or its owner's to tell)
		Mirror d;
		d.OnReady(7, 5.0);
		d.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 5), 1);
		d.Loaded(Cls::kDoor, 0xD00, 10.0);
		assert(!d.SetupUndo(Cls::kDoor, 0xD00, 0, Body(), 10.5) && !d.SetupUndo(Cls::kDoor, 0xD00, 0, Npc(false), 10.5));
		assert(d.SetupUndo(Cls::kDoor, 0xD00, 0, None(), 10.5) == 1 && d.SetupUndo(Cls::kLock, 0xD00, 0, None(), 10.5) == std::nullopt);  // (no lock fact)
		// a change of ours in flight: its answer decides, not the ledger's old value
		Mirror o;
		o.OnReady(7, 5.0);
		o.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 5), 1);
		o.Loaded(Cls::kDoor, 0xD00, 10.0);
		assert(o.Observe(Cls::kDoor, 0xD00, 0, Me(), 1, 1, 10.2) && o.Pending(Cls::kDoor, 0xD00));  // our player shuts it right after the load
		assert(!o.SetupUndo(Cls::kDoor, 0xD00, 0, None(), 10.4));  // (its engine's own causer-less event for it: never the ledger's open put back)
		// the save's state seen before `ready` and handled after it: the replayed ledger goes back on; with no live ledger (the connection lost,
		// or not replayed yet) nothing is put back: the replay's own set shows the ledger's when it comes
		Mirror r;
		r.OnSet(S(Cls::kLock, 0x1686E, 1, 2, 3, 5), 1);
		assert(!r.SetupUndo(Cls::kLock, 0x1686E, 0, None(), 19.5));  // (not replayed yet: not live)
		r.OnReady(7, 20.0);
		assert(!r.Observe(Cls::kLock, 0x1686E, 0, None(), 0x3C, 0, 19.5) && r.Stats().notReady == 1);
		assert(r.SetupUndo(Cls::kLock, 0x1686E, 0, None(), 19.5) == 1);
		r.OnConnectionLost();
		assert(!r.SetupUndo(Cls::kLock, 0x1686E, 0, None(), 19.5));
		// two-state activators and the other classes keep their own holders (WantTwoState, WantPuzzle, DeathRelay): not this rule
		Mirror a;
		a.OnReady(7, 5.0);
		a.OnSet(S(Cls::kAct2, 0xF823B, 1, 2, 3, 5), 1);
		a.Loaded(Cls::kAct2, 0xF823B, 10.0);
		assert(!a.SetupUndo(Cls::kAct2, 0xF823B, 0, None(), 10.5));
		ok("setup undo (r744): a causer-less change refused as the load's own setup, or the save's before the replay, is put back to the live ledger's value");
	}

	void RestartedServer()
	{
		Mirror m;
		m.OnReady(7);
		m.OnSet(S(Cls::kDoor, 0xD00, 1, 2, 3, 500), 1);
		// the server restarts (epoch 8) and replays its ledger from disk: sequence numbers start lower
		assert(m.OnSet(S(Cls::kDoor, 0xD00, 0, 2, 4, 3, 8), 1) == 0);
		assert(m.Stats().epochs == 1 && m.Ledger(Cls::kDoor, 0xD00) == 0);
		ok("a restarted server (new epoch): its replay is applied though its sequence is lower");

		// a restarted server whose ledger no longer has a fact (a wiped campaign): the fact is gone here too, nothing puts it back on the next load
		Mirror w;
		w.OnReady(7);
		w.OnSet(S(Cls::kEnable, 0xE3A79, 0, 2, 3, 500), 1);
		assert(w.Ledger(Cls::kEnable, 0xE3A79) == 0 && w.Loaded(Cls::kEnable, 0xE3A79, 1.0) == 0);
		w.OnReady(8);
		assert(w.Stats().epochs == 1 && !w.Ledger(Cls::kEnable, 0xE3A79) && !w.Loaded(Cls::kEnable, 0xE3A79, 2.0));
		ok("a restarted server (new epoch) without a fact: the old run's ledger is forgotten, not shown again on a load");

		// batch-1119-2124 combat-continuity-ends: the old run's death shown on a load while the game was not connected (a gym fresh start
		// reloads every game, then restarts the server from the pristine campaign): the wolf died again in the new run, was told as a new
		// death, and stayed dead through every later scene. A load between a lost connection and the next `ready` shows nothing of the ledger.
		Mirror d;
		d.OnReady(7);
		d.OnSet(S(Cls::kDeath, 0x9B0DD, 1, 0, 0, 24), 1);
		assert(d.Live() && d.Loaded(Cls::kDeath, 0x9B0DD, 1.0) == 1);
		d.OnConnectionLost();
		assert(!d.Live() && !d.Loaded(Cls::kDeath, 0x9B0DD, 2.0));  // (the reload: the wolf loads alive, as the save has it)
		assert(d.Ready());  // (a causer-less change seen meanwhile is still told on the reconnect)
		d.OnDisconnected();  // the new connection
		assert(!d.Loaded(Cls::kDeath, 0x9B0DD, 3.0));  // (joined, its replay not heard yet)
		d.OnReady(8);  // the new run: no death in its ledger
		assert(d.Live() && !d.Loaded(Cls::kDeath, 0x9B0DD, 4.0));
		ok("a load between a lost connection and the next replay shows nothing of the old ledger (a restarted server's dead stay alive)");

		// the same server, a cut connection that comes back: its replay shows the ledger again, and loads show it from `ready` on
		Mirror r;
		r.OnReady(7);
		r.OnSet(S(Cls::kDeath, 0x9B0DD, 1, 0, 0, 24), 1);
		r.OnConnectionLost();
		assert(!r.Loaded(Cls::kDeath, 0x9B0DD, 1.0));
		r.OnDisconnected();
		assert(r.OnSet(S(Cls::kDeath, 0x9B0DD, 1, 0, 0, 24), 1) == 1);  // (the join replay: shown by its set)
		r.OnReady(7);
		assert(r.Loaded(Cls::kDeath, 0x9B0DD, 2.0) == 1);
		ok("a cut connection to the same server: the replay's set shows the death, and a load after `ready` shows it again");
	}

	void Witnesses()
	{
		// a trigger only our player walked through, in any game: told (the server takes the first witness; there is no cell owner to defer to)
		Mirror m;
		m.OnReady(7);
		auto c = m.Observe(Cls::kEnable, 0xB39C1, 0, None(), 1, 1, 1.0);
		assert(c && c->cause == Cause::kScript);
		// the same script in another game, after our set arrived: an echo, not news (the server already has it)
		Mirror o;
		o.OnReady(7);
		assert(o.OnSet(S(Cls::kEnable, 0xB39C1, 0, 1, c->oseq, 1), 2) == 0);
		assert(!o.Observe(Cls::kEnable, 0xB39C1, 0, None(), 1, 1, 1.5));
		// ... before it arrived: told too (a second witness confirms it at the server)
		Mirror q;
		q.OnReady(7);
		assert(q.Observe(Cls::kEnable, 0xB39C1, 0, None(), 1, 1, 1.1));
		// a replica's doing is still its owner's
		assert(!m.Observe(Cls::kDoor, 0xD00, 1, Npc(false), 1, 1, 2.0));
		ok("witnesses: every game tells a causer-less change it sees; an applied set's echo is not news; replicas never");
	}

	void Deaths()
	{
		Mirror m;
		m.OnReady(7);
		assert(!m.Observe(Cls::kDeath, 0xA1, 1, Npc(false), 1, 1, 1.0, nullptr, false));  // a replica killed by a replica: its owner tells
		auto c = m.Observe(Cls::kDeath, 0xA2, 1, Npc(false), 1, 1, 1.0, nullptr, true);    // the victim is simulated here: whoever killed it
		assert(c && c->causer == 0xA2 && c->cause == Cause::kNpc && !m.Pending(Cls::kDeath, 0xA2));  // (not optimistic: a fact here already)
		assert(m.Observe(Cls::kDeath, 0xA3, 1, Me(), 1, 1, 1.0, nullptr, false));          // our player killed a replica: told too (dup at worst)
		assert(m.Observe(Cls::kDeath, 0xA4, 1, None(), 1, 1, 1.0, nullptr, false));         // a script killed a replica here: told (every game witnesses)
		assert(!AttributeLegacy(Cls::kDeath, None(), true, false).report);                       // baseline: a scripted Kill on a replica was lost
		assert(m.OnSet(S(Cls::kDeath, 0xA1, 1, 3, 1, 4), 1) == 1);
		m.OnUnset({ Cls::kDeath, 0xA1, 5, 7 });  // its cell reset: retracted
		assert(!m.Ledger(Cls::kDeath, 0xA1) && m.Stats().unset == 1);
		ok("deaths: told by the victim's simulator, by the killer's game, or by any game that saw a script kill it; not optimistic; a reset retracts");
	}

	void LoadTimeIsNotAChange()
	{
		// batch-1107-1858: a game loading a save fired TESLockChangedEvent for dozens of locks (the plugin's, then the save's), for references
		// with no 3D; they were told as script changes and 3 split. A causer-less door/lock event with no 3D, or while the game loads, is not a change.
		assert(LoadTime(Cls::kLock, None(), false, false) && LoadTime(Cls::kLock, None(), true, true) && LoadTime(Cls::kDoor, None(), false, false));
		assert(!LoadTime(Cls::kLock, None(), true, false));  // a script locking a door that is here, after the load: a change
		assert(!LoadTime(Cls::kLock, Me(), false, true) && !LoadTime(Cls::kDoor, Npc(true), false, false));  // someone did it: always a change
		assert(!LoadTime(Cls::kEnable, None(), false, false) && !LoadTime(Cls::kDeath, None(), false, false));  // (other classes: their own rules)
		Mirror m;
		m.OnReady(7, 10.0);
		assert(m.OnSet(S(Cls::kLock, 0x177F7, 1, 1, 1, 3), 2) == 1);  // the ledger: locked
		assert(m.AtLoad(Cls::kLock, 0x177F7, 11.0) == 1);              // the save says unlocked at load: not told; shown the ledger's
		assert(m.AtLoad(Cls::kLock, 0xDAF21, 11.0) == std::nullopt);   // no fact: the save's stands (nothing to tell, nothing to show)
		assert(m.Stats().atLoad == 2 && m.Stats().reported == 0);
		assert(!m.Observe(Cls::kLock, 0x177F7, 0, None(), 0x3C, 0, 12.0));  // its 3D up 1 s later, the engine still settling: not news
		assert(m.Observe(Cls::kLock, 0x177F7, 0, None(), 0x3C, 0, 15.0));   // a script unlocking it later: a change
		// a change the sinks saw before `ready` (queued during the load) but handled after it: the save's state
		Mirror r;
		r.OnReady(7, 20.0);
		assert(!r.Observe(Cls::kLock, 0x1686E, 0, None(), 0x3C, 0, 19.5) && r.Stats().notReady == 1);
		assert(r.Observe(Cls::kLock, 0x1686E, 0, None(), 0x3C, 0, 20.5));
		ok("load time: a causer-less door/lock event with no 3D or during a load is not told, the ledger's value is shown; seen before `ready` is the save's");
	}
}

namespace
{
	// A model of default2StateActivator (its .pex, disassembled): SetOpen waits while "busy", goes "busy", plays its animation and waits for it
	// (kAnim), sets isOpen, leaves "busy". Calls waiting on "busy" poll (Utility.Wait(1)) and wake in no set order: `newestFirst` picks it.
	struct Gate
	{
		static constexpr double kAnim = 4.5;  // Helgen Keep's portcullis 000F823B, as the gym measured it: told 4.3-5.3 s after the SetOpen
		bool                    isOpen{ false }, busy{ false }, target{ false }, newestFirst{ false };
		double                  end{ 0.0 };
		std::deque<bool>        waiting;
		void                    SetOpen(bool a_v) { waiting.push_back(a_v); }
		void                    Step(double a_now)
		{
			if (busy && a_now >= end) {
				isOpen = target, busy = false;
			}
			while (!busy && !waiting.empty()) {
				const bool v = newestFirst ? waiting.back() : waiting.front();
				if (newestFirst) {
					waiting.pop_back();
				} else {
					waiting.pop_front();
				}
				if (v != isOpen) {
					busy = true, target = v, end = a_now + kAnim;
				}
			}
		}
	};

	// One game's act2 apply (client/src/Quests.cpp WantTwoState + TellWorldStates) against the gate: the old reading (isOpen; every Set re-arms the
	// try) or the new (TwoStateHeading; TwoStateRearm). The value shown, each 0.1 s.
	std::vector<bool> ApplyTwoState(bool a_new, bool a_newestFirst, const std::vector<std::pair<double, bool>>& a_sets, double a_until)
	{
		Gate g;
		g.newestFirst = a_newestFirst;
		TwoStateHeading     h;
		std::optional<bool> want;
		double              tried = -1e9;
		std::vector<bool>   shown;
		std::size_t         next = 0;
		for (int i = 0; i * 0.1 <= a_until; ++i) {
			const double now = i * 0.1;
			for (; next < a_sets.size() && a_sets[next].first <= now; ++next) {
				if (!a_new || TwoStateRearm(want, a_sets[next].second)) {
					want = a_sets[next].second, tried = -1e9;
				}
			}
			g.Step(now);
			const bool read = a_new ? h.Shown(g.isOpen, g.busy, now) : g.isOpen;
			if (want && read == *want) {
				want.reset();
			} else if (want && now - tried > 6.0) {
				tried = now;
				g.SetOpen(*want);
			}
			shown.push_back(read);
		}
		return shown;
	}

	int Rises(const std::vector<bool>& a_v)
	{
		int n = 0;
		for (std::size_t i = 1; i < a_v.size(); ++i) {
			n += a_v[i] && !a_v[i - 1];
		}
		return n;
	}

	void TwoStates()
	{
		{
			TwoStateHeading h;
			assert(!h.Shown(false, false, 0.0));
			assert(h.Shown(false, true, 1.0));   // SetOpen(true) playing: open, from its first frame
			assert(h.Shown(false, true, 4.0));
			assert(h.Shown(true, true, 5.5));    // isOpen set, the script not yet out of "busy": still open, not the way back
			assert(h.Shown(true, true, 5.5));    // (read again the same frame)
			assert(h.Shown(true, false, 5.6));
			assert(!h.Shown(true, true, 6.0));   // SetOpen(false) playing: shut
			assert(!h.Shown(false, true, 10.5)); // (the same instant on the way down)
			assert(!h.Shown(false, false, 10.6));
			ok("act2: a two-state activator reads as where its SetOpen is taking it, from the animation's start; the instant isOpen flips inside \"busy\" is not the way back");
			// a SetOpen the other way waiting on "busy" starts the instant the first ends: never seen out of "busy"
			TwoStateHeading r;
			assert(r.Shown(false, true, 0.0));
			assert(r.Shown(true, true, 4.5));                                 // (the rise's end, or the fall's start: not yet known)
			assert(!r.Shown(true, true, 4.5 + kTwoStateTurn));                 // still busy with isOpen set: the fall
			assert(!r.Shown(true, true, 8.0) && !r.Shown(false, false, 9.1));  // shut at its end (isOpen false, out of "busy")
			assert(!r.Shown(false, false, 9.2));
			ok("act2: a move the other way that began the instant the last ended reads as its own way within kTwoStateTurn");
		}
		{
			// the gym's scene: the host's script raises the gate at t=0; the party hears what the host's game reads, when it reads it
			Gate            host;
			TwoStateHeading h;
			host.SetOpen(true);
			double oldAt = -1.0, newAt = -1.0;
			for (int i = 0; i <= 80; ++i) {
				const double now = i * 0.1;
				host.Step(now);
				const bool shown = h.Shown(host.isOpen, host.busy, now);
				if (oldAt < 0 && host.isOpen) {
					oldAt = now;
				}
				if (newAt < 0 && shown) {
					newAt = now;
				}
			}
			assert(oldAt >= Gate::kAnim - 1e-9 && oldAt < Gate::kAnim + 0.2);  // (the old reading: the party heard of it 4.5 s late, every other screen that far behind)
			assert(newAt >= 0 && newAt < 0.2);
			ok("act2: the game that raises the gate tells it as the animation starts, not 4.5 s later when isOpen flips (the other screens no longer start 4.5 s behind)");
		}
		{
			// sc-act2-script-only-in-guest-normal, Freya at the fresh start: the same 1 told on three frames running, the fixture's 0 a second later
			const std::vector<std::pair<double, bool>> sets{ { 0.0, true }, { 0.1, true }, { 0.2, true }, { 1.0, false } };
			bool                                       oldStale = false;
			for (bool newest : { false, true }) {
				const auto o = ApplyTwoState(false, newest, sets, 30.0);
				oldStale = oldStale || Rises(o) > 1 || o.back();
				const auto n = ApplyTwoState(true, newest, sets, 30.0);
				assert(Rises(n) == 1 && !n.back());  // risen once (the first SetOpen, already playing), then shut for good
				for (std::size_t i = 60; i < n.size(); ++i) {
					assert(!n[i]);  // (shut from the end of the rise on: no SetOpen(true) left waiting behind "busy")
				}
			}
			assert(oldStale);  // the old rule: the extra SetOpen(true)s, queued behind "busy", raised it again after the 0 (as seen in game)
			ok("act2: a value told again while its SetOpen plays queues no second SetOpen; the later 0 is the last word (no gate rising again in one game)");
		}
	}
}

void BountyFact()
	{
		constexpr std::uint32_t kRiverwood = 0x267EA, kWhiterun = 0x267E3;
		{
			const Bounty b{ 40, 1000, true };
			assert(UnpackBounty(PackBounty(b)) == b && PackBounty({}) == 0 && UnpackBounty(0).None());
			assert(UnpackBounty(PackBounty({ 99999, 0, false })).nonViolent == kBountyMax);  // (capped, never spills into the violent bits)
			ok("bounty: non-violent, violent and player-enemy pack into one fact value and back");
		}
		{
			// Session 1: Bjorn's game loads a save with no crime; the campaign has none. He assaults Hod (violent 40, Riverwood an enemy).
			BountyWatch w;
			w.Loaded({});
			assert(!w.Seen(kRiverwood, { 0, 40, true }, 1.0));  // (nothing before the conform: the ledger may not be here yet)
			assert(w.Conform({}, [](std::uint32_t) { return std::optional<std::int32_t>{}; }, 2.0).empty());
			const auto r = w.Seen(kRiverwood, { 0, 40, true }, 2.5);
			assert(r && UnpackBounty(*r) == (Bounty{ 0, 40, true }));  // reported: the campaign's fact from now on
			assert(!w.Seen(kRiverwood, { 0, 40, true }, 3.0));          // once
			// he pays the fine: none, reported (the fact follows him to none)
			const auto paid = w.Seen(kRiverwood, {}, 9.0);
			assert(paid && *paid == 0 && !w.Seen(kRiverwood, {}, 10.0));
			ok("bounty: a crime of this session is reported once as the campaign's fact (any crime, no gate); a fine paid reports none");
		}
		{
			// The relaunch, case A: the campaign holds Bjorn's Riverwood bounty; the save he loads was made before the crime (none in it).
			// Case B: a save made after it (the same state). Case C: a save from before the campaign with a Whiterun bounty it never had.
			const std::int32_t fact = PackBounty({ 0, 40, true });
			auto ledger = [&](std::uint32_t f) { return f == kRiverwood ? std::optional<std::int32_t>(fact) : std::nullopt; };
			BountyWatch a;
			a.Loaded({});
			auto ca = a.Conform({ kRiverwood }, ledger, 1.0);
			assert(ca.size() == 1 && ca[0].first == kRiverwood && ca[0].second == UnpackBounty(fact));  // restored after the relaunch
			assert(!a.Seen(kRiverwood, {}, 1.5));                                                       // (quiet while the Papyrus calls land)
			assert(!a.Seen(kRiverwood, UnpackBounty(fact), 5.0));                                       // landed: nothing to report
			BountyWatch b;
			b.Loaded({ { kRiverwood, UnpackBounty(fact) } });
			assert(b.Conform({ kRiverwood }, ledger, 1.0).empty());  // already the campaign's: nothing to apply
			BountyWatch c;
			c.Loaded({ { kWhiterun, { 25, 0, false } } });
			auto cc = c.Conform({ kRiverwood }, ledger, 1.0);
			assert(cc.size() == 2 && cc[0].first == kWhiterun && cc[0].second.None() && cc[1].first == kRiverwood);  // the save's own: none
			assert(!c.Seen(kWhiterun, {}, 5.0));
			ok("bounty: after a relaunch every game shows the campaign's bounty: restored where the save lacks it, the save's own conformed to none");
		}
		{
			// mq-run round 56 (the leg-9 crash): Freya's save has Whiterun 1050; the campaign has none. The conform makes it none, but the
			// engine shows the save's 1050 again after the quiet: not reported as hers (the old code made it the campaign's fact), shown as
			// the campaign's again; a crime of this session on top of it is reported as before.
			BountyWatch w;
			w.Loaded({ { kWhiterun, { 1050, 0, false } } });
			auto cf = w.Conform({}, [](std::uint32_t) { return std::optional<std::int32_t>{}; }, 1.0);
			assert(cf.size() == 1 && cf[0].first == kWhiterun && cf[0].second.None());
			assert(!w.Seen(kWhiterun, { 1050, 0, false }, 5.0));  // the save's value back: never the campaign's fact
			const auto re = w.TakeReassert();
			assert(re.size() == 1 && re[0].first == kWhiterun && re[0].second.None() && w.TakeReassert().empty());
			assert(!w.Seen(kWhiterun, { 1050, 0, false }, 6.0));  // (quiet while the reassert lands)
			const auto now = w.Seen(kWhiterun, { 1090, 0, false }, 10.0);
			assert(now && UnpackBounty(*now) == (Bounty{ 1090, 0, false }));  // a theft of this session on top of it: reported
			BountyWatch off;
			off.saveGuard = false;
			off.Loaded({ { kWhiterun, { 1050, 0, false } } });
			(void)off.Conform({}, [](std::uint32_t) { return std::optional<std::int32_t>{}; }, 1.0);
			assert(off.Seen(kWhiterun, { 1050, 0, false }, 5.0));  // the off switch: as before
			ok("bounty: the save's own crime state coming back after the conform is never told as the campaign's fact (shown as the campaign's again)");
		}
		{
			// mq-run round 162 (round 141's leak): melee-orgnar gave the host Riverwood 40/40; the gym's fresh start restarted the server from the
			// pristine campaign, but the host loaded the checkpoint still holding the old run as live, so its load conform put 40/40 back. The
			// new run (no bounty) must put that right: NewRun owes the conform again, against the new run's ledger.
			const std::int32_t fact = PackBounty({ 40, 40, true });
			auto oldRun = [&](std::uint32_t f) { return f == kRiverwood ? std::optional<std::int32_t>(fact) : std::nullopt; };
			auto fresh = [](std::uint32_t) { return std::optional<std::int32_t>{}; };
			BountyWatch w;
			w.Loaded({});  // (the checkpoint save: no crime)
			auto raced = w.Conform({ kRiverwood }, oldRun, 1.0);
			assert(raced.size() == 1 && raced[0].second == UnpackBounty(fact));  // the leak: the old run's fact shown after the load
			w.NewRun();
			assert(w.ConformOwed() && !w.Seen(kRiverwood, UnpackBounty(fact), 5.0));  // (never told to the new run as a crime of ours)
			auto put = w.Conform({}, fresh, 6.0);
			assert(put.size() == 1 && put[0].first == kRiverwood && put[0].second.None());  // the fresh ledger's word: bounty 0
			assert(!w.Seen(kRiverwood, {}, 10.0) && !w.Seen(kRiverwood, {}, 11.0));       // landed: nothing to report
			// a crime of ours the new run has not acked yet (re-sent from before the restart) is left as it is
			BountyWatch p;
			p.Loaded({});
			(void)p.Conform({}, fresh, 1.0);
			const auto mine = p.Seen(kRiverwood, { 0, 40, true }, 2.0);
			assert(mine);
			p.NewRun();
			assert(p.Conform({}, fresh, [&](std::uint32_t f) { return f == kRiverwood; }, 3.0).empty());
			ok("bounty: a new run of the server conforms our crime state again: the old run's bounty a raced load kept is put to the fresh ledger's none");
		}
		{
			// A campaign with the bounty (round 162, the other side): a reload gives it back once; a server restart of the same campaign (its
			// ledger persisted) changes nothing; another reload gives it back once again (absolute values: never doubled).
			const std::int32_t fact = PackBounty({ 0, 40, true });
			auto ledger = [&](std::uint32_t f) { return f == kRiverwood ? std::optional<std::int32_t>(fact) : std::nullopt; };
			BountyWatch w;
			w.Loaded({});
			auto first = w.Conform({ kRiverwood }, ledger, 1.0);
			assert(first.size() == 1 && first[0].second == UnpackBounty(fact));
			assert(!w.Seen(kRiverwood, UnpackBounty(fact), 5.0));
			w.NewRun();
			assert(w.Conform({ kRiverwood }, ledger, 6.0).empty());  // already shown: nothing applied, nothing told
			assert(!w.Seen(kRiverwood, UnpackBounty(fact), 10.0));
			w.Loaded({});  // a reload of a save from before the crime
			auto again = w.Conform({ kRiverwood }, ledger, 11.0);
			assert(again.size() == 1 && again[0].second == UnpackBounty(fact));  // exactly once, the campaign's value (set, never added)
			assert(!w.Seen(kRiverwood, UnpackBounty(fact), 15.0));
			ok("bounty: the campaign's bounty comes back after a reload exactly once, and a server restart of the campaign leaves it as it is");
		}
		{
			// The fact reaches only Bjorn's game (his character scope); Freya's mirror never takes it.
			Mirror bjorn, freya;
			bjorn.AlsoAcceptScope(kCharacter | 3);
			freya.AlsoAcceptScope(kCharacter | 2);
			const Set s{ Cls::kBounty, kRiverwood, PackBounty({ 0, 40, true }), Cause::kPlayer, 0x14, 3, 1, 1, 7, kCharacter | 3 };
			assert(bjorn.OnSet(s, 3) == PackBounty({ 0, 40, true }) && !freya.OnSet(s, 2));
			ok("bounty: a character's fact applies only in that character's game");
		}
	}

// (r747) a trigger volume the server runs: this game's own engine event for it is dropped, for the bodies the server tests (batch-1214-0224
// stall-mq204-81-activate: 000B39C6 disabled itself and set MQ204 82 in two games at their own entries while the server's party gate held it)
void TriggersTheServerRuns()
{
	// the rule: a server that runs the quests, a listed volume, a body the server tests (r760: the [Experimental] ServerTriggers gate went with
	// its off path, and so did its gate-off case)
	assert(DropOwnTrigger(true, true, true, TrigBody::kOurPlayer));
	assert(DropOwnTrigger(true, true, false, TrigBody::kOurPlayer));   // (players: the server always has their poses)
	assert(DropOwnTrigger(true, true, true, TrigBody::kPlayerBody));   // another player's body here: that player's own pose is the server's
	assert(DropOwnTrigger(true, true, true, TrigBody::kNpc));          // `pn`: the server tests the placed NPCs too (r683)
	assert(!DropOwnTrigger(true, true, false, TrigBody::kNpc));        // `p`: it does not, so the engine's event stays
	for (const auto b : { TrigBody::kCreatedActor, TrigBody::kDeadActor, TrigBody::kThing }) {
		assert(!DropOwnTrigger(true, true, true, b));  // bodies the server never tests: an 0xFF actor, a corpse, an item (a weapon on a rack)
	}
	// (r955) a weapon rack's box (`whole`): the server judges every body in it, the weapon on the rack too
	for (const auto b : { TrigBody::kOurPlayer, TrigBody::kPlayerBody, TrigBody::kNpc, TrigBody::kCreatedActor, TrigBody::kDeadActor, TrigBody::kThing }) {
		assert(DropOwnTrigger(true, true, true, b, true));
		assert(!DropOwnTrigger(true, false, true, b, true) && !DropOwnTrigger(false, true, true, b, true));  // not listed, or no server story
	}
	assert(!DropOwnTrigger(false, true, true, TrigBody::kOurPlayer));  // a game that runs its own quests (no server story)
	assert(!DropOwnTrigger(true, false, true, TrigBody::kOurPlayer));  // a volume the server did not name (a trap, OnTrigger, unknown)
	ok("a listed trigger's own engine event is dropped for our player, another player's body and (pn) a placed NPC; never for a body the server does not test");
	// the wire: `hold <p|pn> <part>/<parts> <form> ..`
	const auto h = ParseTrigHold("pn 1/2 000B39C6 000B817D");
	assert(h && h->npcs && h->part == 1 && h->parts == 2 && h->forms.size() == 2 && h->forms[0] == 0x000B39C6u);
	const auto p = ParseTrigHold("p 2/2 0010660B");
	assert(p && !p->npcs && p->part == 2 && p->forms.size() == 1);
	assert(ParseTrigHold("p 1/1") && ParseTrigHold("p 1/1")->forms.empty());  // (an empty list: the server runs none alone)
	for (const char* bad : { "", "x 1/1 000B39C6", "p 1 000B39C6", "p 0/1 000B39C6", "p 3/2 000B39C6", "p 1/1 zz", "p 1/1 00000000", "pn 1/9999 1" }) {
		assert(!ParseTrigHold(bad));
	}
	ok("hold: parsed whole or refused whole (a bad form drops the part)");
	// the set: part 1 starts afresh (a rejoin, a new server); later parts add; a stray part is refused
	TrigHoldSet s;
	assert(!s.Take(*p) && s.Size() == 0);  // part 2 of no list
	assert(s.Take(*h) && s.Has(0x000B39C6) && s.Npcs() && !s.Complete());
	assert(!s.Take(*ParseTrigHold("pn 2/3 0010660B")));  // another list's part count
	assert(s.Take(*ParseTrigHold("pn 2/2 0010660B")) && s.Complete() && s.Has(0x0010660B) && s.Size() == 3);
	assert(s.Take(*ParseTrigHold("p 1/1 000B817D")) && s.Complete() && !s.Npcs() && !s.Has(0x000B39C6) && s.Has(0x000B817D));  // a new list
	s.Clear();
	assert(!s.Has(0x000B817D) && !s.Complete());
	ok("hold: the kept list is the latest list's parts; a new part 1 replaces it");
}

int main()
{
	std::printf("statepipe_test\n");
	TriggersTheServerRuns();
	BountyFact();
	ServerEnableEcho();
	ServerEnableKeep();
	Attributes();
	Digests();
	Stamps();
	Codec();
	ReportOnce();
	ReceiverApplies();
	RaceTwoPlayers();
	DenyAndTimeout();
	RepeatedClaimPutBack();
	LedgerBeatsSave();
	AnEnableUndoneBeforeItWasSeenIsPutBack();
	SetupUndoPutsTheLedgerBack();
	ABodysDoorIsPutBack();
	AnUntoldDoorIsAlwaysPutBack();
	AStalledSwingDoesNotHoldTheLedgerOff();
	ASwingThatStoodStillBeforeTheFirstWordIsStalledAtOnce();
	AnOlderWordNeverUndoesTheServersFact();
	RestartedServer();
	Deaths();
	Witnesses();
	LoadTimeIsNotAChange();
	TwoStates();
	{
		// (StatePipeCrime) the thief's game tells an NPC's crime hostility (our player is the causer, the NPC a replica here)
		Mirror t;
		t.OnReady(7);
		auto c = t.Observe(Cls::kHostile, 0xA2C94, 1, Me(), 1, 1, 1.0, nullptr, false);
		assert(c && c->cause == Cause::kPlayer);
		// the Realm: party 1's fact reaches party 1's games, never a stranger's
		Mirror member, stranger;
		member.AcceptScope(kParty | 1);
		stranger.AcceptScope(kParty | 2);
		const Set s{ Cls::kHostile, 0xA2C94, 1, Cause::kPlayer, 0x14, 2, 1, 1, 7, kParty | 1 };
		assert(member.OnSet(s, 1) == 1 && !stranger.OnSet(s, 3) && stranger.Stats().otherScope == 1);
		std::printf("  ok  crime hostility: told by the thief's game (naming the thief); party scopes apply only to their party's games\n");
	}
	{
		// a told value carried out by our engine after the server moved on is not a witness (sc-act2-script-normal, batch-1118-0857: the seeded
		// open gate reached a game, a 0 came in meanwhile, and the engine finishing the 1 was told back: SPLIT, the games disagreeing)
		Mirror g;
		g.OnReady(7, 0.0);
		assert(g.OnSet(S(Cls::kAct2, 0xF823B, 1, 0, 0, 1), 2) == 1);
		g.Showing(Cls::kAct2, 0xF823B, 1, 10.0);  // (the client applies the seed)
		assert(g.OnSet(S(Cls::kAct2, 0xF823B, 0, 3, 5, 2), 2) == 0);
		g.Showing(Cls::kAct2, 0xF823B, 0, 10.2);  // (then the party's 0)
		const char* why = "";
		assert(!g.Observe(Cls::kAct2, 0xF823B, 0, None(), 1, 1, 10.5, &why));  // (the 0 shown: an echo, as before)
		assert(!g.Observe(Cls::kAct2, 0xF823B, 1, None(), 1, 1, 10.8, &why));  // the engine's SetOpen(true) finishing after the 0 was set out: not news
		assert(g.Observe(Cls::kAct2, 0xF823B, 1, None(), 1, 1, 10.2 + kApplyEcho + 0.1, &why));  // after the window: a real change
		Mirror h;
		h.OnReady(7, 0.0);
		assert(h.OnSet(S(Cls::kAct2, 0xF823B, 1, 0, 0, 1), 2) == 1);
		h.Showing(Cls::kAct2, 0xF823B, 1, 10.0);
		h.OnSet(S(Cls::kAct2, 0xF823B, 0, 3, 5, 2), 2);  // (the party's 0 arrives while the engine is still carrying out the 1: not shown yet)
		assert(!h.Observe(Cls::kAct2, 0xF823B, 1, None(), 1, 1, 11.0, &why));  // the engine finishing the told 1: not news
		assert(h.Observe(Cls::kAct2, 0xF823B, 1, None(), 1, 1, 10.0 + kApplyEcho + 0.5, &why));  // long after: a script really opened it: told
		Mirror k;
		k.OnReady(7, 0.0);
		k.OnSet(S(Cls::kAct2, 0xF823B, 0, 0, 0, 1), 2);
		k.Showing(Cls::kAct2, 0xF823B, 0, 10.0);
		assert(k.Observe(Cls::kAct2, 0xF823B, 1, None(), 1, 1, 11.0, &why));  // a script opening it right after a told 0: a change, told
		std::printf("  ok  act2: our engine carrying out a value the server told us (within kApplyEcho) is not a witness; a script's other value is\n");
	}
	std::printf("statepipe_test: %d ok\n", g_n);
	return 0;
}
