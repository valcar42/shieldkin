// Co-op combat and world (sk/net/Coop.h): the wire formats the server's rules speak (server-rs/src/coop.rs quotes the same
// lines), the XP arithmetic, and the game's side of the exactly-once give. Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/Coop.h"
#include "sk/net/Protocol.h"

#include <cassert>
#include <cmath>
#include <cstdio>
#include <map>

using namespace sk::net;
using namespace sk::net::coop;

namespace
{
	struct Bag
	{
		std::map<std::uint32_t, int> items;
		std::vector<AliasRef>        pointed;  // the aliases the last add was told to point at the copy
		bool                         inMenu = false;
		Transfers                    t;
		explicit Bag(const std::string& pid) :
			t(pid, { [this](std::uint32_t i) { return items[i]; }, [this](std::uint32_t i, int n) { items[i] -= n; },
						 [this](std::uint32_t i, int n, const std::vector<AliasRef>& a) { items[i] += n; if (!a.empty()) pointed = a; }, [this] { return inMenu; } }) {}
	};
}

int main()
{
	// 1. The server's lines parse: what coop.rs tests quote.
	const auto k = ParseKilled("000A1B2C 2 0003DF4D 4 1 OneHanded 18");
	assert(k && k->victim == 0x000A1B2C && k->by == 2 && k->base == 0x0003DF4D && k->level == 4 && k->quest && k->skill == "OneHanded" && k->share == 18);
	assert(!ParseKilled("000A1B2C 2 0003DF4D 4 1 OneHanded") && !ParseKilled("00000000 2 0 1 0 - 0"));
	const auto sc = ParseScale("3 2.200 1.200");
	assert(sc && sc->n == 3 && std::fabs(sc->health - 2.2f) < 1e-5f && std::fabs(sc->damage - 1.2f) < 1e-5f);
	assert(sc->gold == 1.0f);  // (no fourth field: an older server)
	const auto sg = ParseScale("3 2.200 1.200 0.750");
	assert(sg && sg->n == 3 && std::fabs(sg->gold - 0.75f) < 1e-5f && std::fabs(sg->health - 2.2f) < 1e-5f);
	assert(ParseScale("1 1.000 1.000 1.000")->gold == 1.0f && ParseScale("2 1.6 1.1 0")->gold == 0.0f);
	assert(!ParseScale("3 2.2 1.2 1.5") && !ParseScale("3 2.2 1.2 -0.1") && !ParseScale("3 2.2 1.2 nan") && !ParseScale("3 2.2 1.2 0.75 9"));
	assert(!ParseScale("3 0.100 1.0") && !ParseScale("3 99 1.0") && !ParseScale("0 1 1") && !ParseScale("3 nan 1"));
	const auto r1 = ParseRespawn("door 000F8237 0005DF01 0.400");
	assert(r1 && r1->kind == "door" && r1->form == 0x000F8237 && r1->via == 0x0005DF01 && std::fabs(r1->hp - 0.4f) < 1e-5f);
	const auto r2 = ParseRespawn("player 1 0 0.400");
	assert(r2 && r2->kind == "player" && r2->form == 1);
	assert(ParseRespawn("here 0 0 0.400") && !ParseRespawn("moon 1 0 0.4") && !ParseRespawn("door 000F8237 0.400"));
	// (mq-run round 110) beside a mate at the server's checked spot: same space (no anchor), another space (a load door to MoveTo by)
	const auto r3 = ParseRespawn("spot 3 0000003C 54300.0 -78580.5 14456.0 00000000 0.400");
	assert(r3 && r3->kind == "spot" && r3->form == 3 && r3->space == 0x3C && r3->via == 0 && std::fabs(r3->y + 78580.5f) < 1e-2f && std::fabs(r3->hp - 0.4f) < 1e-5f);
	const auto r4 = ParseRespawn("spot 1 000133C6 1.0 2.0 64.0 0001B1F1 0.400");
	assert(r4 && r4->space == 0x000133C6 && r4->via == 0x0001B1F1 && r4->z == 64.0f);
	assert(!ParseRespawn("spot 3 00000000 1 2 3 0 0.4") && !ParseRespawn("spot 3 0000003C nan 2 3 0 0.4") && !ParseRespawn("spot 3 0000003C 1 2 3 0.4"));
	// what a game sends is what the server's kill line takes
	assert(KillPayload(0x000A1B2C, 0x0003DF4D, 4, true, "OneHanded", 37.5f) == "000A1B2C 0003DF4D 4 1 OneHanded 37.5");
	assert(KillPayload(0x1, 0, 1, false, "", 0.0f) == "00000001 00000000 1 0 - 0.0");

	// 1b. The party gold share: 75 of 100 at 0.75; small gains are fair over time through the carried fraction; never more than the gain
	{
		GoldShare g;
		assert(g.Kept(100, 0.75) == 75 && g.Kept(0, 0.75) == 0 && g.Kept(-5, 0.75) == 0 && g.Kept(40, 1.0) == 40 && g.Kept(40, 1.5) == 40 && g.Kept(40, 0.0) == 0);
		GoldShare c;
		int       total = 0, kept[4];
		for (int i = 0; i < 4; ++i) {
			total += kept[i] = c.Kept(1, 0.75f);
		}
		assert(kept[0] == 0 && kept[1] == 1 && kept[2] == 1 && kept[3] == 1 && total == 3);
		GoldShare h;
		int       sum = 0;
		for (int i = 0; i < 1000; ++i) {
			const int k = h.Kept(3, 0.75f);
			assert(k >= 0 && k <= 3);
			sum += k;
		}
		assert(sum >= 2249 && sum <= 2250);  // 1000 x 3 x 0.75
	}

	// 2. Scaling arithmetic: a maximum going from x1.6 (two players) to x2.8 (four) on a 100 HP base adds 120.
	assert(std::fabs(HealthDelta(100.0f, 1.6f, 2.8f) - 120.0f) < 1e-3f);
	assert(std::fabs(HealthDelta(100.0f, 2.8f, 1.0f) + 180.0f) < 1e-3f);

	// 3. Skill experience: gains within a level, across a level, and a fall that isn't a level.
	assert(std::fabs(XpGain({ 20, 10.0f, 50.0f }, { 20, 14.5f, 50.0f }) - 4.5f) < 1e-5f);
	assert(std::fabs(XpGain({ 20, 48.0f, 50.0f }, { 21, 3.0f, 52.0f }) - 5.0f) < 1e-5f);
	assert(XpGain({ 20, 30.0f, 50.0f }, { 20, 2.0f, 50.0f }) == 0.0f);
	assert(XpGain({ 20, 30.0f, 50.0f }, { 25, 2.0f, 50.0f }) == 0.0f);

	// 4. Assets.
	assert(AssetForm("gold") == 0xF && AssetForm("form:0001397D") == 0x0001397D && !AssetForm("form:00000000") && !AssetForm("sword") && !AssetForm("form:0001397"));
	assert(AssetText(0xF) == "gold" && AssetText(0x0001397D) == "form:0001397D");

	// 5. A give, the two games' sides, with the server's lines in between (docs/design/economy.md).
	const std::string PA = "aaaaaaaaaaaaaaaa", PB = "bbbbbbbbbbbbbbbb", op = PA + "/r1";
	Bag giver(PA), taker(PB);
	giver.items[0x1397D] = 5;
	const auto ask = giver.t.Ask("r1", PB, 0x1397D, 3);
	assert(ask.name == "give" && ask.payload == PA + " r1 " + PB + " form:0001397D 3");
	assert(giver.t.Tick().payload == PA);
	// nothing leaves before the server says take; the take removes once, a repeat only answers
	assert(giver.items[0x1397D] == 5);
	auto out = giver.t.OnServer("take", op + " form:0001397D 3");
	assert(out.size() == 1 && out[0].name == "taken" && out[0].payload == PA + " " + op && giver.items[0x1397D] == 2);
	out = giver.t.OnServer("take", op + " form:0001397D 3");
	assert(out.size() == 1 && out[0].name == "taken" && giver.items[0x1397D] == 2);
	// the receiver adds once
	std::string note;
	out = taker.t.OnServer("deliver", op + " form:0001397D 3 " + PA, &note);
	assert(out.size() == 1 && out[0].name == "ack" && out[0].payload == PB + " " + op && taker.items[0x1397D] == 3 && !note.empty());
	out = taker.t.OnServer("deliver", op + " form:0001397D 3 " + PA);
	assert(out.size() == 1 && out[0].name == "ack" && taker.items[0x1397D] == 3);

	// 6. The save is the truth: what a game has applied is kept with the inventory; a save from before the give lacks the tokens,
	//    tells the server (Loaded) and is told again.
	assert(giver.t.Applied().contains("t:" + op) && taker.t.Applied().contains("d:" + op));
	assert(taker.t.Loaded().name == "loaded" && taker.t.Loaded().payload == PB + " d:" + op);
	Bag older(PB);                     // the receiver loads the save from before: nothing applied, no item
	assert(older.t.Loaded().payload == PB);
	out = older.t.OnServer("deliver", op + " form:0001397D 3 " + PA);  // the server's replay
	assert(out[0].name == "ack" && older.items[0x1397D] == 3);
	Bag giver2(PA);                    // the giver loads the save from before: has the 5 again and no token
	giver2.items[0x1397D] = 5;
	out = giver2.t.OnServer("take", op + " form:0001397D 3");  // the server's replay
	assert(out[0].name == "taken" && giver2.items[0x1397D] == 2);
	// a save that has applied it is not applied to again
	Bag same(PB);
	same.t.Restore(taker.t.Applied());
	out = same.t.OnServer("deliver", op + " form:0001397D 3 " + PA);
	assert(out[0].name == "ack" && same.items[0x1397D] == 0);
	// a return (a cancelled give owed back) is its own token
	out = giver2.t.OnServer("return", PA + "/r2 form:0001397D 1");
	assert(out[0].name == "ack" && giver2.items[0x1397D] == 3);
	out = giver2.t.OnServer("return", PA + "/r2 form:0001397D 1");
	assert(giver2.items[0x1397D] == 3);

	// 7. A giver without the item refuses; refusals and dones are told to the player; junk is ignored.
	out = giver.t.OnServer("take", PA + "/r9 form:0001397D 9", &note);
	assert(out.size() == 1 && out[0].name == "refuse" && out[0].payload == PA + " " + PA + "/r9 lack" && giver.items[0x1397D] == 2 && !note.empty());
	assert(giver.t.OnServer("refused", PA + "/r9 lack", &note).empty() && note.find("lack") != std::string::npos);
	assert(giver.t.OnServer("done", op, &note).empty() && note == "Given.");
	assert(giver.t.OnServer("take", "x").empty() && taker.t.OnServer("deliver", "r form:0001397D 0 x").empty() && taker.t.OnServer("nonsense", "").empty());
	assert(taker.t.OnServer("deliver", "r form:00000000 4 x").empty());

	// 8. Quest objects: the aliases they fill travel with the give and the receiver is told to point them at its copy; held while a
	//    menu or dialogue is up (the server asks again); the claim is read live, so none after the quest let go of the item.
	const std::vector<AliasRef> claim{ { 0x0001A2B3, 5 }, { 0x0001A2B3, 6 } };
	assert(MetaText(claim) == "q:0001A2B3/5,q:0001A2B3/6" && ParseMeta(MetaText(claim)) == claim && ParseMeta("").empty());
	for (const char* bad : { "x:1", "q:0001A2B3", "q:0001A2B3/", "q:0001A2B/5", "q:0001A2B3/5x", "q:00000000/5", "q:0001A2B3/5,junk" }) {
		assert(ParseMeta(bad).empty());
	}
	const auto qask = giver.t.Ask("r7", PB, 0x1397D, 1, claim);
	assert(qask.payload == PA + " r7 " + PB + " form:0001397D 1 q:0001A2B3/5,q:0001A2B3/6");
	assert(giver.t.Ask("r8", PB, 0x1397D, 1).payload.find("q:") == std::string::npos);  // an item no alias holds has no claim
	Bag holder(PB);
	holder.inMenu = true;
	out = holder.t.OnServer("deliver", PA + "/r7 form:0001397D 1 " + PA + " q:0001A2B3/5,q:0001A2B3/6");
	assert(out.empty() && holder.items[0x1397D] == 0 && !holder.t.Applied().contains("d:" + PA + "/r7"));  // not now: unanswered, replayed later
	holder.inMenu = false;
	out = holder.t.OnServer("deliver", PA + "/r7 form:0001397D 1 " + PA + " q:0001A2B3/5,q:0001A2B3/6");
	assert(out.size() == 1 && out[0].name == "ack" && holder.items[0x1397D] == 1 && holder.pointed == claim);
	holder.pointed.clear();
	out = holder.t.OnServer("deliver", PA + "/r7 form:0001397D 1 " + PA + " q:0001A2B3/5,q:0001A2B3/6");
	assert(out[0].name == "ack" && holder.items[0x1397D] == 1 && holder.pointed.empty());  // a replay points nothing again
	out = holder.t.OnServer("deliver", PA + "/r9 form:0001397D 1 " + PA);
	assert(out[0].name == "ack" && holder.pointed.empty());  // an ordinary item: no alias touched
	Bag q2(PA);
	q2.items[0x1397D] = 1;
	q2.inMenu = true;
	assert(q2.t.OnServer("take", PA + "/r7 form:0001397D 1").empty() && q2.items[0x1397D] == 1);  // not taken mid-dialogue
	q2.inMenu = false;
	assert(q2.t.OnServer("take", PA + "/r7 form:0001397D 1")[0].name == "taken" && q2.items[0x1397D] == 0);
	// a return (a cancelled give) points the giver's aliases back at their copy
	out = q2.t.OnServer("return", PA + "/r7 form:0001397D 1 q:0001A2B3/5");
	assert(out[0].name == "ack" && q2.items[0x1397D] == 1 && q2.pointed.size() == 1);

	// the assist rule: a foe that dies to an NPC or the environment still counts for a player who hit it lately
	{
		DamageLedger d;
		const double t0 = 1000.0;
		d.Note(0xA1, t0);
		assert(d.Recent(0xA1, t0 + 5.0));
		assert(d.Recent(0xA1, t0 + kAssistWindow));         // right at the edge still counts
		assert(!d.Recent(0xA1, t0 + kAssistWindow + 0.5));  // past it: gone
		assert(!d.Recent(0xA1, t0 + 1.0));                  // (and forgotten)
		assert(!d.Recent(0xB2, t0));                        // never hit
		d.Note(0xC3, t0);
		d.Note(0xC3, t0 + 18.0);                            // a fresh blow renews it
		assert(d.Recent(0xC3, t0 + 30.0));
		d.Note(0xD4, t0);
		d.Sweep(t0 + 100.0);
		assert(d.Size() == 0);
		assert(CreditsUs(true, false, true));    // our own kill
		assert(CreditsUs(false, true, true));    // a Kynesgrove guard's kill of a dragon we hurt
		assert(!CreditsUs(false, false, true));  // a death we had no part in
		assert(!CreditsUs(true, true, false));   // not a foe (a friend, a bystander)
	}

	{  // the killer's name, the same in every game (death-race: the killer's own game said "#2")
		assert(PlayerName(2, 2, "Freya", "") == "Freya");   // our own id: our own name (the names table holds the others only)
		assert(PlayerName(2, 3, "Bjorn", "Freya") == "Freya");  // another player: the table's name
		assert(PlayerName(2, 3, "Bjorn", "") == "#2");     // an id nobody named yet
		assert(PlayerName(0, 0, "Bjorn", "") == "#0");     // not joined: never our name for id 0
		assert(PlayerName(2, 2, "", "") == "#2");          // no name configured
	}

	{  // the Story Guardian defers to the server: never restores an actor the server says is dead or whose body its stream holds
		assert(GuardianRestores(true, false, false));    // a local kill the server has not decided: the Guardian's to undo
		assert(!GuardianRestores(true, true, false));    // the server says dead (its NPC stream): stays dead here
		assert(!GuardianRestores(true, false, true));    // the server's corpse / knock-down stream holds his body (round 4's stand-ups)
		assert(!GuardianRestores(true, true, true));
		assert(!GuardianRestores(false, false, false));  // nothing to restore
	}

	{  // the Story Guardian: a friendly story NPC a player killed is restored; a quest's foe dies for good unless its alias protects it
		assert(GuardianUndoes(true, true, false, false));   // Balgruuf, Delphine: friendly, in an alias, killed by a player
		assert(!GuardianUndoes(true, true, true, false));   // MQ103's boss (allow_dead), MQ104's dragon (reserves, quest_object)
		assert(GuardianUndoes(true, true, true, true));     // a foe the quest marks essential / protected: the engine's own rule
		assert(!GuardianUndoes(true, false, false, false)); // the story kills its own (Lokir, Helgen's dragon): never undone
		assert(!GuardianUndoes(false, true, false, false)); // nobody's alias: not the Guardian's
	}
	{  // a foe of the party is the party's word: a townsperson one engine calls hostile is not one (batch-1120-0542 leg 1, Hod)
		assert(!PartyFoe(false, true, true, false, kWhyAngry));         // Hod, angry in the host's save only, no crime fact: not a foe
		assert(!PartyFoe(false, true, true, false, kWhyAngry | kWhyCombat | kWhyRelation));
		assert(!PartyFoe(false, true, true, false, 0));                 // hostile here for no cause we can name: still not the party's
		assert(PartyFoe(false, true, true, true, kWhyAngry));           // a villager angered by a crime the party has (the `hostile` fact)
		assert(PartyFoe(true, false, true, false, 0));                  // the server fights the party with it (a guard in a server fight)
		assert(PartyFoe(false, true, true, false, kWhyReaction));       // Helgen's Imperials on Ralof's side: their factions' reaction
		assert(PartyFoe(false, true, true, false, kWhyCrimeEnemy | kWhyAngry));  // a hold at war with the player: the faction's
		assert(PartyFoe(false, true, true, false, kWhyBounty));         // a guard and our own bounty
		assert(PartyFoe(false, true, false, false, 0));                 // a wolf, a bandit, a draugr: this engine's hostility is enough
		assert(!PartyFoe(false, false, false, false, 0));
		// (round 104, HitPartyWord) the blow told to the server: the Hunter 0010190C (crime faction, a server fight) is told; off, as the run
		assert(HitSyncFoe(true, true, true, true, false, true));
		assert(!HitSyncFoe(false, true, true, true, false, true));       // the old rule: a crime faction is never told (the run)
		assert(HitSyncFoe(true, true, false, true, true, false));        // the server fights it: told, whatever this engine or its story says
		assert(HitSyncFoe(true, false, true, false, false, true));       // a wolf, a bandit: as before
		assert(HitSyncFoe(false, false, true, false, false, true));
		assert(!HitSyncFoe(true, false, true, true, false, false));      // Hod, angry in one save only: not told (m9k2), as before
		assert(!HitSyncFoe(false, false, true, true, false, false));
		assert(HitSyncFoe(true, false, true, true, false, true));        // a villager the party's crime made a foe (the `hostile` fact)
		assert(!HitSyncFoe(true, false, true, false, true, false));      // a story NPC's own fight in this engine (round 87): not told
		assert(!HitSyncFoe(true, false, false, false, false, false));
		// the Guardian, with it: Hod killed by a player while only the host's engine called him hostile is restored
		assert(GuardianUndoes(true, true, PartyFoe(false, true, true, false, kWhyAngry | kWhyCombat), false));
		assert(!GuardianUndoes(true, true, PartyFoe(false, true, false, false, 0), false));  // MQ103's boss: still the quest's to kill
	}
	{  // a story NPC is never lost (batch-1120-1949 leg 1: Gerdur, killed in the fight the host's violent bounty began)
		assert(StoryKeeps(true, true, kWhyBounty | kWhyCrimeEnemy | kWhyCombat, false));  // Gerdur, by the host: a foe of the party, kept
		assert(StoryKeeps(true, true, kWhyCombat, false));                     // Gerdur killed by Hadvar in a town fight
		assert(StoryKeeps(true, true, 0, false));                              // a villager in an alias killed by accident
		assert(!StoryKeeps(true, true, kWhyBounty, true));                     // a dragon killed her: the story kills its own
		assert(!StoryKeeps(true, true, kWhyReaction | kWhyCombat, false));     // a war foe (Helgen's Imperials on Ralof's side)
		assert(!StoryKeeps(true, false, kWhyCombat, false));                   // no crime faction: MQ103's boss is the quest's to kill
		assert(!StoryKeeps(false, true, kWhyBounty, false));                   // no running quest holds it
		// goes down, not dead, while a crime's fight lasts; not at peace (Lokir's archers), not a war foe
		assert(KeepDown(true, true, kWhyBounty | kWhyCombat));
		assert(KeepDown(true, true, kWhyAngry));
		assert(!KeepDown(true, true, 0));
		assert(!KeepDown(true, true, kWhyCombat | kWhyFactionEnemy));
		assert(!KeepDown(true, false, kWhyCombat));
		assert(!KeepDown(false, true, kWhyCombat));
	}
	{  // a crime-faction NPC hostile for a cause only this game has, with no party fact, is put right in every game's copy
		assert(CalmUnfactedHostility(false, true, kWhyAngry, false, false));                  // Alvor at load in the host's game
		assert(CalmUnfactedHostility(false, true, kWhyCombat, false, false));                 // a fight on a player only this engine started
		assert(!CalmUnfactedHostility(false, true, kWhyAngry, true, false));                  // the party's `hostile` fact: kept
		assert(!CalmUnfactedHostility(false, true, kWhyAngry, false, true));                  // our crime just seen, its fact on the way: kept
		assert(!CalmUnfactedHostility(true, true, kWhyAngry, false, false));                  // the server's fight: the server's to end
		assert(!CalmUnfactedHostility(false, false, kWhyAngry, false, false));                // no crime faction (a bandit): not ours to calm
		assert(!CalmUnfactedHostility(false, true, 0, false, false));                         // calm already
		assert(!CalmUnfactedHostility(false, true, kWhyCombat | kWhyReaction, false, false)); // Helgen's Imperials: the factions' fight
		assert(!CalmUnfactedHostility(false, true, kWhyAngry | kWhyBounty, false, false));    // a guard and our bounty: the guards' business
		// measured (batch-1120-1324): the host's save, CrimeFactionWhiterun player-enemy and a violent 40 with no campaign bounty:
		// the save's own crime state, conformed; Alvor (angry, fighting) and Hod (fighting) put right, not the party's foes
		assert(CalmUnfactedHostility(false, true, kWhyPlayerCrime | kWhyCombat | kWhyAngry, false, false));
		assert(CalmUnfactedHostility(false, true, kWhyPlayerCrime, false, false));
		assert(!PartyFoe(false, true, true, false, kWhyPlayerCrime | kWhyCombat));
	}
	{  // a copy whose AI is elsewhere (a replica, the server's puppet): our own bounty with its faction makes no fight on this screen only
		// mq-run round 57, leg 7: Delphine in Freya's game, CrimeFactionWhiterun player-enemy by Freya's own violent 40 (the campaign's bounty)
		assert(!CalmUnfactedHostility(false, true, kWhyCrimeEnemy | kWhyCombat, false, false));        // the old rule kept it (a "shared" cause)
		assert(CalmReplicaHostility(false, true, false, kWhyCrimeEnemy | kWhyCombat, false, false));    // now put right on the replica
		assert(CalmReplicaHostility(false, true, false, kWhyBounty, false, false));
		assert(CalmReplicaHostility(false, true, false, kWhyAngry, false, false));                      // the one-game causes as before
		assert(!CalmReplicaHostility(false, true, false, kWhyCrimeEnemy, true, false));                 // a witness's `hostile` fact: kept
		assert(!CalmReplicaHostility(false, true, false, kWhyCrimeEnemy, false, true));                 // our crime just seen: kept
		assert(!CalmReplicaHostility(true, true, false, kWhyCrimeEnemy, false, false));                 // the server's fight
		assert(!CalmReplicaHostility(false, true, true, kWhyCrimeEnemy | kWhyBounty, false, false));    // a guard and our bounty: the guards'
		// mq-run round 58 (ReplicaGuardCalm): a guard replica's hostility for our bounty alone is on our screen only: put right, as a
		// villager's; the guard whose AI runs here keeps it (its engine is the authority, streamed); off, the old rule
		assert(BountyMakesGuardFoe(true, true, false, true));                                             // the guard's own engine: its call
		assert(!BountyMakesGuardFoe(true, true, true, true));                                             // a replica: our bounty is no fact for it
		assert(BountyMakesGuardFoe(true, true, true, false));                                             // the gate off: as round 57
		assert(!BountyMakesGuardFoe(false, true, false, true) && !BountyMakesGuardFoe(true, false, false, true));
		assert(CalmReplicaHostility(false, true, false, kWhyCrimeEnemy | kWhyBounty, BountyMakesGuardFoe(true, true, true, true), false));
		assert(!CalmReplicaHostility(false, true, false, kWhyCrimeEnemy | kWhyBounty, true, false));     // a witness's fact: kept
		assert(!CalmReplicaHostility(false, true, false, kWhyCrimeEnemy | kWhyReaction, false, false)); // a war: the same in every game
		assert(!CalmReplicaHostility(false, false, false, kWhyCombat, false, false));                   // a bandit: the engine's
		assert(!CalmReplicaHostility(false, true, false, 0, false, false));                             // calm already
	}
	{  // a flyer's kill held by the engine's deferred kill: ended so the death shows (Mirmulnir 0005A6CA, batch-1112-0242)
		assert(EndFlightDeferral(false, 2));   // cruising, the kill only counted
		assert(EndFlightDeferral(false, 3));   // hovering
		assert(!EndFlightDeferral(true, 2));   // it died: nothing to end
		assert(!EndFlightDeferral(false, 0));  // on the ground: Kill did not take for another reason, nothing of the flight's
	}

	{  // (round 87, OwnFightStop) leg 11's Paarthurnax: story-held, no crime faction, his own fight on the host's player in the host's engine
		const std::uint32_t own = kWhyCombat;
		assert(StoryOwnFight(true, false, false, false, own));            // no foe of the party: this engine's alone
		assert(StoryOwnFight(true, false, false, false, kWhyAngry | kWhyRelation));
		assert(!StoryOwnFight(true, false, true, false, own));            // the server fights him with the party: its foe
		assert(!StoryOwnFight(true, false, false, true, own));            // a party fact (a crime's `hostile`, a player `target`)
		assert(!StoryOwnFight(true, false, false, false, own | kWhyReaction));    // a shared cause (MQ104's dragon, a draugr boss): every game's
		assert(!StoryOwnFight(true, false, false, false, own | kWhyFactionEnemy));
		assert(!StoryOwnFight(false, false, false, false, own));          // no quest holds it (a wolf, a bandit): the engine's word, as before
		assert(!StoryOwnFight(true, true, false, false, own));            // a crime faction: TownCalm's (CalmUnfactedHostility)
		// the same NPC under PartyFoe alone (the old rule): a foe, because the engine says so and it has no crime faction
		assert(PartyFoe(false, true, false, false, own));
		// stopped in the game that runs its AI, on a player or a body, the server running fights, after the grace
		assert(StopsOwnFight(true, true, true, true, true, kOwnFightGrace));
		assert(StopsOwnFight(true, true, true, true, true, 60.0));
		assert(!StopsOwnFight(true, true, true, true, true, kOwnFightGrace - 0.5));  // the server may still take a real foe's fight
		assert(!StopsOwnFight(false, true, true, true, true, 60.0));      // the switch off
		assert(!StopsOwnFight(true, false, true, true, true, 60.0));      // the server runs no fights (--server-combat off): the engine's
		assert(!StopsOwnFight(true, true, false, true, true, 60.0));      // a puppet or a replica here: its AI is not ours to stop
		assert(!StopsOwnFight(true, true, true, false, true, 60.0));      // fighting an NPC, not the party
		assert(!StopsOwnFight(true, true, true, true, false, 60.0));      // a foe of the party
	}

	std::puts("coop: ok");
	return 0;
}
