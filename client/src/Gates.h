#pragma once

// Experimental co-op features, each OFF unless ShieldKin.ini says otherwise (DownedClamp and NetIds are ON: the fixture passed them) ([Experimental] in Data/SKSE/Plugins/ShieldKin.ini, read
// once). Off, the game behaves exactly as before the feature existed. Turn one on only after the fixture (tools/linux/coop-fixture.sh)
// has shown it in the game.
//
//   HitSync=1       attacker-side hits: a blow of ours is told to the others and a mate's blow applied on our copy (the server run
//                   with --hits; NetIds=1 as well for foes that exist only as spawns). Only foes of the party are ever relayed or
//                   applied (never a guard, a citizen or a story NPC), and a relayed blow never has our player as the aggressor.
//                   (default ON since 2026-11-12: the server's fights (fights.rs, on by default since 11-10, --hits with it) take the
//                   players' blows only through it; off, no blow ever reached them: batch-1112-0417 stall-mq104-70-kill, 118 s of
//                   swings and 0 blows on Mirmulnir, who kept all 1991 health, and the Sanctum boss died only in the striker's own game)
//   DoorLocks=1     a door's lock changed in a game by anything but our player's activation (a Solitude resident locking up for the night, in
//                   the game that simulates them) is told to the others like an activation is (Doors.cpp; qMQ202az: the reconciler's churn)
//   DownedClamp=1   (default on) a downed player stays down until a mate raises them (the engine stands the essential player up at once)
//   QuestGive=1     quest objects can be given to a party member, their aliases following the item (the server run with --quest-give)
//   QuestCarry=1    (default on) the campaign's quest items (QuestCarry.cpp; server questitems.rs, --no-quest-carry): this game reports the quest
//                   objects its player holds; the server hands one to us when its carrier is away and takes back a stale or foreign copy
//   StoryGrants=1   (default on, r966) what story quests give their player (items, gold, shout words, souls, spells, perks, faction ranks, map
//                   markers) comes from the server's own run of the quest scripts and is given to every player of the campaign once, including those
//                   absent when it happened (docs/design/campaigns.md; the server needs the campaign ledger)
//   Arbitration=1   contested interactions (an item or container item two players reach for, a lever, a seat, a plant;
//                   talking to a person is the server's dialogue instead, Talk.cpp)
//                   wait for the server's grant, so exactly one player wins and the others see the winner's result
//                   (docs/design/interaction-arbitration.md; Arbitration.cpp; the server arbitrates always)
//   PersonalLoot=1  loot is personal: each player takes their own copy of every container, corpse, loose item and plant without racing
//                   the others (quest items stay one shared copy). Held back and granted by the same shieldkin.arb requests, so it
//                   works with Arbitration=0 too (then only these classes wait; levers and seats are untouched)
//                   (docs/design/loot.md; the server's classes own, ownh, ownc)
//   Grudges=1       enemies that remember: the party's tactics go to the server; a foe that outlives a fight is remembered, adapts, and comes back
//                   (with a squad picked against the party's tactics, if the server runs --grudge-squads); the server run with --grudges
//                   (docs/design/coop-balance.md section 12; Grudges.cpp)
//   WorldClock=1    (default ON since r874, 12-20; =0 off. world-clock PASS 74x, last batch-1220-1020. The server's clock is on by default
//                   too (SK_WORLD_CLOCK=0 off) and seeds itself from the start saves' GameDaysPassed/TimeScale (clock.rs seed_from_save), so
//                   it runs, answers Wait/Sleep and arms the saves' timers with no world host: the sim lane, a hostless gym)
//                   one time of day, date and weather for every game of the session: the server owns the clock (started with --world-clock),
//                   the games follow it (slew small differences, snap large ones behind a load or a fade), apply its weather, and turn Wait and
//                   Sleep into a party action; the Realm has its own clock that nobody can wait forward (docs/design/world-clock.md; Clock.cpp)
//   Loadouts=0      fast loadout swaps (docs/design/loadouts.md; Loadouts.cpp): named sets of weapons, ammo, shout, armour and potions kept in the
//                   co-save, swapped by a wrist wheel (or a bot's "!loadout swap"), the armour re-kit timed by the server in combat, the gear
//                   shown on the avatars, a best-for-weapon armour suggestion and counter hints (the server's shieldkin.loadout always answers)
//   NetIds=1        (default on) a kill, or a blow, on an actor that exists only as a spawn is told by its NetId
//   AvatarHardening=1  other players' bodies act as players, not NPCs (docs/design/avatar-interactions.md fixes 1, 2, 4): essential and
//                   invulnerable with health pinned, every magic effect refused (MagicTarget::AddTarget gate), nothing leaves a body's pack,
//                   not a stealth-meter observer, unaggressive, in the player faction, no voice; and !give refuses stolen goods (Avatars.cpp, Coop.cpp)
//   BodyNoAssault=1 (default on) a blow on another player's body, or by one, is never an assault: the engine's victim's turn and assault alarm
//                   are skipped for any pair with a body (no crime, witness, bounty or Story Manager Assault; AssaultRules.h, Avatars.cpp)
//   DeathRelay=1    (default on) a death in the game that simulates the actor (any killer: an ally NPC, a script, a scene, a dragon's death sequence) is told to the
//                   others at once and applied there, loaded or not (DeathRelay.cpp; qMQ205b: the Time-Wound dragon dead on the host, alive in Freya's game)
//   Delivery=1      delivery guarantees (docs/design/delivery.md; Net.cpp): the shared timeline (clock sync with the server), stamps (tick, seq) on what we
//                   send, stamped events held until our playback time reaches their tick, and the resume outbox's game side (a resumed session
//                   resends what it sent lately; replayed copies whose twin already arrived are skipped). Needs a server run with --delivery.
//                   (r516) It does NOT gate the server's caps line: that is always read (PuppetRules.h RouteCaps; the host-puppet answer, world_strict).
//   (DoorFacts: retired r882, r880 category 7. Its player-use half (a race's later use wins everywhere, retries per load with a
//                   backoff, held for the next load) is Doors.cpp's only path; a game-run NPC's door use is no fact)
//   AiShows=1       (default on, r871) the server AI's visible effects (`ShieldKin.Show`: a graph event, an attack's draw / loose, a
//                   cosmetic arrow) played on the puppet (Quests.cpp ShowAi; docs/design/visible-effects.md); a server-driven NPC's own
//                   arrowRelease launches nothing (Attack.cpp). 0: ignored, as an older client ignores the command
//   AiShowBolts=1   (default on, r891) a server-cast spell's bolt (`ShieldKin.Show` launch, arg 12 the spell) drawn as a cosmetic projectile:
//                   the spell's projectile with no spell on it (no effect, no damage in any game: the server's Missile decides the hit).
//                   0: no bolt drawn (the cast animation still plays)
//   AiShowAmmo=1    (default on, r996) a server NPC's arrow (`ShieldKin.Show` launch, arg 12 the ammo) is the one the server named, the same on
//                   every screen, whether or not the copy has any equipped. 0: the copy's own equipped ammo only (a puppet has none: no arrow)
//   AiShowBow=1     (default on, r996) a server NPC's draw (`ShieldKin.Show` attack, arg 5 the bow) puts the named bow in the copy's hand first.
//                   0: the draw plays with whatever the copy holds
//   HitDrawPower=1  (default on, r891) our arrow's hit line carries the bow's draw (`p=`, the projectile's power 0.35..1) for the server's
//                   arrow damage (main.rs server_damage, COMBAT.md). 0: not sent (the server takes a full draw)
//   NpcEdges=1      NPC attack/bow/cast starts made robust on the WORLD stream (Npcs.cpp): a toggle bit per new action (back-to-back swings),
//                   flags newest-tick-wins per replica (a reordered old batch can't replay a swing), edges older than 0.5 s consumed unplayed
//   HoldOrders=1    a story command (kEngineCmd) whose target isn't in memory here yet is held (10 min, cap 1024, latest per ref and kind) and run
//                   when the target appears, instead of failing for good (Quests.cpp)
//   Corrections=1   an NPC replica's late snapshot that disagrees with what was extrapolated blends in over ~0.3 s instead of popping (a jump over
//                   512 units is a teleport, shown at once) (Npcs.cpp, sk/net/Interp.h Corrector)
//   PuppetTeleportSnap=0 (r769; off until a gym run shows it) a step of a puppet's stream no movement type makes in its time (sk/net/Interp.h
//                   IsTeleport: 7400 units a second, Dragon_Flying_MT's, + 256) is shown as a jump in every game, never interpolated, with the
//                   real motion's speed; a held copy's walk stops; in the jump's frame a copy whose new place is held (PlaceRule) stands at
//                   the server's last place before it (client/src/PuppetPlace.h). b440's Irileth: three copies at three points of the line
//   StatePipe=1     (default on) the state-change pipeline (docs/design/state-pipeline.md; StatePipe.cpp; the server run with --state-pipe): doors, locks and deaths
//                   captured at the engine whatever caused them (our player, an NPC whose AI runs here, a script in a cell we own), ordered and
//                   ledgered by the server, applied in its order by every game, the ledger over the save; Doors.cpp's and DeathRelay's own
//                   telling stand down for those classes while the server runs it
//   StatePipeAct2=1 (with StatePipe) two-state activators and puzzles (rotors, keyholes) through the pipeline: the activators near our player
//                   scanned each second, attributed to whoever used them or the lever driving them lately; Doors.cpp's and Quests.cpp's three
//                   telling paths (watch after activation, chained levers, the unattributed scan) stand down for them
//   StatePipeItems=1 (default ON since r873, 12-20: the four sc-item-* scenes PASS on every run since 12-07, last batch-1219-0919; =0 off; with StatePipe; the server runs --state-pipe) arbitration's grants as ledgered facts: an item another player took
//                   (item) and a quest item another player took out of a shared container (cont) are applied here whenever the reference is in
//                   memory, replayed to a game that joins or comes back, with no 15 min limit (Arbitration.cpp's g_owed keeps working too)
//   LeveledPickEngineBuild=0 (mq-run round 277; off until leveled-templated-fight passes in game; VR only) the server's pick is built by
//                   the engine's own leveled reset and roll (its roll answered with the pick), not a bare base swap: templated picks too
//   LeveledPickSettle=1 (r473; ON since build 417: leg 03 ran crash-free with it twice on build 413, 12-11) LeveledPick's engine-changing steps wait for the load to settle
//                   (1.5 s and 45 frames after the Loading Menu, the cell attached, 0.75 s down before a rebase), one per pass
//   LeveledPickBare=1 (r473; default as before) 0: no bare base swap, only the engine's own build (LeveledPickEngineBuild) or its own roll
//   LeveledPickAway=1 (r1006) a leveled actor in memory whose cell is not attached yet is made the server's pick there, before its 3D and any fight
//   LeveledPickHoldsDown=1 (r1006) one taken down to be swapped stays down until it is the pick: UnshownReport does not enable it, its old kind's
//                   combat ends, its moment down is not reported; enabled by something else with its old 3D up: taken down again
//   LeveledPickBuildDown=1 (r1006; with LeveledPickEngineBuild) an engine build in an attached cell goes through our own down and show-again,
//                   so its 3D is asked for (without it the host's Wolf was never drawn)
//   LeveledPickRecheck=1 (r1006) every pick is looked at again when a load closes (the save's own roll may be back)
//   LeveledPick=1 (default on; with StatePipe; unproven in game until leveled-same-kind passes) a placed leveled actor is the server's pick here
//                   (the `lvl` fact, server-rs leveledpick.rs): rebased to the NPC_ the server rolled before its 3D, else taken down, rebased and shown
//   HeadFacts=1 (mq-run round 270; default on since 12-25, proven in game on build 463 by probe-r938-head-facts; with StatePipe) an actor's head off is the server's fact
//                   (`head`, the server's decapitation: Helgen's block, a clip's Decapitate): applied here by Actor::Decapitate once its 3D is
//                   loaded, again after a reload; replayed to joiners. No headset assumption. Server: SK_HEAD_FACTS
//   OpenOnAttach=0 (mq-run round 372; off until sc-act2-script-away passes in game) a two-state activator is loaded here only with its 3D and
//                   its cell attached; on its arrival the ledger's value is put on once (SetOpen, or its script's SetDefaultState on a kept
//                   3D); a queued SetOpen for an older value is not run after a newer fact (OpenOnAttachRules.h)
//   RideSeatFromServer=1 (mq-run round 392; on since batch 455, =0 off; the ride probe is its in-game proof) MQ101's cart ride: a seated player is held at the
//                   server's horse pose + the cart's hitch + the player's own seat (RideSeatRules.h), not at the cart reference's read-back;
//                   the cart is drawn from the same pose and brought to its rider when it is not loaded. The once-a-second `ride-seat:`
//                   line is logged either way. With the server's seat facts (state class 20 `ride` + `shieldkin.ride seats`, rideseats.rs)
//                   every slot's seat is the fact's row, the host's included (its engine's vehicle link and sitting idle stay, only its
//                   position is written), and the other players' bodies are placed at the server's pose + their own rows and sent the
//                   cart's sitting idle (Avatars.cpp RideBody). No headset assumption
//   CartKeyframed=1 RideOwnHide=1 RideOwnBring=1 RideOwnFirstSeat=1 (r860; MQ101's opening with a cart of one's own, server owncarts.rs)
//                   a hitched cart keyframed with pitch/roll 0 (put back at the ride's end); the other players hidden while `shieldkin.ride
//                   own` is 1; a ride's unloaded cart and riders brought within 6144 while it is 1; a far first seat reached under a fade
//   Act2Settle=1 (mq-run round 286; a correction, on wherever two-state activators are shared: the world path and StatePipeAct2) a two-state
//                   activator is never re-applied while it moves to the told value or our SetOpen toward it is on its way (kTwoStateSettle), our own
//                   report's echo is acked not applied, and a causer-less reading taken while it moves or while a told value is put on is not
//                   news (sk::net::state::TwoStateApply/TwoStateReport; Karthspire's drawbridge flap, batch-1202-1033). 0 = the old rule.
//                   Server: SK_ACT2_SETTLE (the per-reference settle table)
//   ScanRebaseline=1 (mq-run round 286; a correction under StatePipe/StatePipeAct2) the puzzle/two-state scan's record is forgotten on a save
//                   load, a new game and arrival in a new space: the first scan after is a silent baseline (the ledger's put on), never a change
//                   (round 271's fault, which the server's SK_LOAD_GUARD only refused). 0 = the old record survives
//   PlayerUseInput=1 (r558, Arbitration.cpp playeruse; the server's SK_PLAYER_USE_INPUT, server-rs/src/playeruse.rs) our own player's press on
//                   an Activator (a pillar, a lever, a button) goes to the server as input (`shieldkin.use` `press <boot> <seq> <form> <space>`),
//                   every press, sequence-numbered; the server runs its OnActivate on its VM and tells every game the result. With it on, an
//                   Activator is never claimed through arbitration (the press is its one path into the server's scripts: never run twice).
//                   0 = no press is sent (with Arbitration=0 the server's scripts never hear an activator: leg 03, r557)
//   AnimFacts=1 (r567, StatePipe.cpp animfact; the server's SK_ANIM_STATE_FACTS, server-rs/src/storyfacts.rs) the open/close state a server
//                   script left on an object by its animation alone (Ustengrav's sprint gates; state class 21 `anim`, value pair << 1 | open)
//                   is played here (ObjectReference.PlayAnimation of the pair's event) once its 3D is loaded, again after each new load of its
//                   3D, never twice for the same value on the same load. A correction of a divergence: on. 0 = the fact is held, not shown
//   VoteDropDead=1 (r594, Vote.cpp; leg 08 on build 412, batch-1211-0239) a party vote this game holds open is dropped when the server no
//                   longer stands behind it: the connection went (or came back) and the server did not say the vote again within 5 s, or
//                   its time ran out 30 s ago with no decision. Before, only the slow hold ended ("the connection went and the server did
//                   not say it again"): the vote stayed open here for good, its box could stay up, and the gym's eyes showed it to the
//                   pilots as a live vote (every talk in the scenes after it waited for it). A correction of a divergence: on. 0 = the
//                   vote stays until a decision or the next vote
//   GreetTakesPlayer=1 (r598, Talk.cpp; leg 07 on build 411, batch-1211-0057: the embassy guard's forced greet) a conversation the
//                   server starts with our player (a forced greet) takes the player as the engine's ForceGreet does: movement and jumping
//                   are held (ControlMap's enabled bits, the vote's way; no console freeze; the player is not turned: a comfort fault in a
//                   headset), and the open (the player's Activate of the speaker) is tried again every 1.5 s until the Dialogue Menu is up or the
//                   server ends the conversation (up to 20 s, the server's own unopened bound). The controls come back when the menu
//                   shows, the conversation ends, the connection goes, a load starts, or at 25 s. Before, one Activate was fired and a
//                   menu not up in 6 s was left `engine`: Bjorn ran on along the walkway, no menu, and the party walked off the guard's
//                   post. 0 = one try, the 6 s bound, the player free
//   SetupPutBack=0 (r744, StatePipe.cpp; off until the gym shows it) a causer-less door, lock or enable change this game does not tell
//                   because it is the load's own setup (its cell's script within kLoadSettle of the load: a weapon rack's trigger disabling
//                   the rack) or the save's state before the ledger's replay is put back to the ledger's value, and an enable whose load
//                   already showed the ledger's is held kHold like one this game put on. 0 = refused and left on screen (the racks' 74 s)
//   OwnRackTriggersStop=1 (r955, 12-22, Quests.cpp OwnTriggerStopped) a weapon rack's box the server names in `shieldkin.trig whole`: its enter and
//   leave are dropped here for every body, an item too (server racks.rs SK_RACK_TRIGGERS; probe-r880-rack-enable-hold). 0: only as `hold`
//   OwnSetupScriptsStop=1 (r888, Quests.cpp SendEventHook, SetupRules.h) a placed reference's OnLoad, OnCellAttach and OnCellLoad are dropped
//                   by this game's VM once the server said it runs them (`shieldkin.setup runs 1`): the server's run reaches every game as
//                   its calls. 0 = each game runs its own copy too (a spawner's critter twice, a lever's Activate twice)
//   OwnEventScriptsStop=1 (r975, 12-23, Quests.cpp SendEventHook, SetupRules.h DropOwnEvent) a placed reference the server names in a
//     `shieldkin.trig ev-<family>` list (server SK_OWN_EVENTS: death, combat, dest, read, unload, hit): our own VM drops that event for it, so
//     its script runs once, on the server. Each family is turned off alone on the server. 0: our engine runs its copy too.
//   OwnGraphEventsStop=1 (r1082, 12-27, Quests.cpp SendEventHook, SetupRules.h DropOwnGraph) a placed thing the server names in `shieldkin.trig
//     graph` (server SK_OWN_GRAPH_EVENTS: its script sets a stage from its own graph's event, Helgen's tower wall): our own VM drops that event. 0: both run
//   OwnTrapSetup=1 (r978, 12-23, Quests.cpp OwnSetupDropped, SetupRules.h kTraps) a trap's own OnLoad, OnCellAttach and OnCellLoad run in this
//     game although OwnSetupScriptsStop drops the others': DartTrap and TrapFlamethrower fire only while their own `isLoaded`, set there. 0: dropped too.
//   OwnUseScriptsStop=1 (r974, 12-23, Quests.cpp SendEventHook, SetupRules.h DropOwnUse) a placed activator the server names in `shieldkin.trig
//   use` (server ownuse.rs SK_USE_SCRIPTS): its OnActivate is dropped by this game's VM, the server's one run shows here. 0: both run
//   StoryScriptsServer=1 (r1065, 12-26, Quests.cpp SendEventHook, StoryScriptRules.h) no engine event reaches a script of a quest the server runs, or of
//     one of its aliases, in this game's VM: default-deny, the rows of StoryScriptRules.h kOwnPlayers aside. 0: each game runs its own copy too
//   GoodbyeSaid=1 (r1088, 12-27, Talk.cpp Update, TalkWire.h KeepsEnded) the party's goodbye is said in the holder's menu though the server's `end` came
//     with it while the vote's box was up. 0: forgotten with the conversation, the menu left open
//   ServerStartKept=1 (r1088, 12-27, Story.cpp OnQuestStarted, EncounterRules.h kOwnSpawnGrace) this game's copy of an actor-making quest or encounter the
//     server started is kept, whatever stage it stands at; one it did not start is stopped after 1 s. 0: known by a stage only, stopped at once
//   StoryScriptsEveryQuest=1 (r1085, 12-27, StoryScriptRules.h ServersQuest) ... of every quest in the server's load order, whether or not the server has
//     told a stage of it. 0: a quest it has told no stage of keeps its scripts here (build 472: each game's golden claw set MS13 40 itself)
//   StagePutBackNow=1 (r1085, 12-27, Quests.cpp ConformToLedger, sk/net/StageRule.h PutBackNow) a stage the server says that is below the one this game
//     shows is put on at once (server SK_STAGE_ANSWER). 0: after the 1.5 s settle and 2 s for a refused SetStage
//   TalkOverLastLine=1 (r1092, 12-27, Talk.cpp ForgetLastSpeaker, TalkWire.h ForgetsLastSpeaker) a granted talk with the server's NPC opens though its
//     voice still plays the line of a menu closed before. 0: the engine queues it, the queue is dropped, the menu stays up empty
//   PressFromEvent=1 (r1049, 12-26, Arbitration.cpp OnOurActivateEvent, PressRules.h) our player's use of such an activator reaches the server when
//     its activation is blocked too (a lever this game holds as a trap's trigger, a script's BlockActivation): the engine then raises the
//     event and never calls the base's Activate, the one place that told the press. Once a press, whichever tells it. 0: such a press is lost
//   (ServerTriggers: r747, productionized by r760, no key any more: a trigger volume the server runs alone (the server's `hold` list, sent at
//                   our join) never fires its own copy in this game's engine for a body the server tests itself (Quests.cpp); stall-mq204-81-activate
//                   PASS with it in its own launch on gym/mq-int-436, batch-1214-0848/f6776450-1, and on in every Act 1 config leg since 12-14;
//                   its off path, every game's engine running its own copy, is gone)
//   HoldsKeepStore=0 (r750, Talk.cpp + Vote.cpp, ControlsRules.h; off until a gym run proves it) the forced greet's hold (movement and
//                   jumping) and the vote's slow hold (activate and attack) take and give back their controls as the Papyrus natives do:
//                   ToggleControls with storeState on, so the copy the engine stores as a Dialogue Menu opens (and loads back as it closes)
//                   takes them too. Leg 06 (batch-1214-0627): the hold given back with the menu up, its close put the copy stored while it
//                   held back: Freya's movement and jumping off for good (14 of 14 such greets that day). 0 = the live word alone (before)
//   ControlsReportStored=0 (r750, Story.cpp ControlsBits, ControlsRules.h; off until a gym run proves it) the controls this game reports
//                   (the divergence detector's, the server's SK_PLAYER_LOCK_FOLLOW) are the engine's stored copy while there is one (a
//                   Dialogue Menu, a crafting menu, a chair, a horse, bleedout: what the game goes back to), else the live word. Before, a
//                   Dialogue-Menu-only mask whose "unset" mark 0xFF was also "all on" kept the first change made under the menu to its close
//                   (Bjorn's six `player controls` divergences, 1133-1272 of leg 06). 0 = that mask, as before
//   UpOnLoad=1 (r567, Coop.cpp; r560's host down at the fresh start) a load that clears our own co-op down tells the server "up" (the
//                   message a revive or !getup sends), and the gym's !getup sends "up" even when our flag is already clear: the server
//                   raises a player it holds down (coop.rs "up") and ignores it otherwise. 0 = the load clears the flag silently (down
//                   on every other screen until the bleed-out)
//   ActivatorFacts=1 (mq-run round 286, built round 292: StatePipe.cpp usefact; ON since build 417: karthspire-chain-shared passed in game on build 413, 12-11; with StatePipe) a one-shot activator whose script acts only
//                   for its own game's player (Karthspire's chain 000511A4: solved flag + fires off) is a party fact (state class 19 `use`): our
//                   player's use is told, and every other game runs the activation as its own player once, when the reference is loaded.
//                   Server: SK_USE_FACTS
//   PartyMarks=1 (mq-run round 276; default ON since r874, 12-20, =0 off: batch-1220-0958 showed it working in game, all three games
//                   AddToMap, the trip granted, all arrived; travel-party-map's marker moved to one its checkpoint lacks; with StatePipe and PartyTravel) the map markers the party
//                   discovered are the server's facts (state class 18 `mark`): our player's new can-travel markers are told (polled from
//                   currentMapMarkers); every fact is applied here by the engine's ObjectReference.AddToMap(true) (shown, can fast travel),
//                   so every game's map and every trip plan (Travel.cpp Choose) are the party's. Server: SK_PARTY_MARKS
//   MarksNewRun=1 (r1093, 12-27; StatePipe.cpp mark, PartyMapRules.h; headless: party_map_test) a new run of the server ends the last one's party
//                   map here: its markers are not put on our map again, not told to the new server in `seen` and planned to by no trip, and the next
//                   save loaded is looked at anew. 0 = the set of every server since the game started is kept (build 473: Ivarstead)
//   NewRunForgets=1 (r1097, 12-28; NewRun.cpp, NewRunRules.h; headless: new_run_test) a server that does not resume our session is a new world: every
//                   module on NewRun.cpp's list drops what the last one told it (its queued commands, trips, weather, gates, uses, heads ..), at
//                   the welcome or, for the ledger's `state` facts, at its first new word. 0 = each module's own older rule only
//   TripsFromParty=1 (r1093, 12-27; Travel.cpp Choose, PartyMapRules.h; headless: party_map_test) a trip is planned only to markers the server's
//                   ledger has as the party's; one it refused as `unknown` is not planned to for 300 s, so the next ask names the nearest it
//                   does have. 0 = any marker on this game's own map, asked again after every refusal
//   EquipHands=0 (mq-run round 270; off until hands-equip-same passes in game; with PlayerReports) our player's equip report names the
//                   hand (L/R/B/N, and an armour's biped slots): the server keeps each character's hands (server-rs hands.rs) for the story's
//                   GetEquippedItemType (MQ101 256). Server: SK_EQUIP_HANDS
//   QuestItemCounts=0 (mq-run round 270; off until qitem-count-dup passes in game; with QuestCarry) the quest-item census carries each
//                   item's count (`<form>@<camp>@<aliases>@<n>`): a duplicate copy is seen by the server and taken back (`want <form> 1 .. dup`)
//   StatePipeTraps=1 (default ON since r873, 12-20: trap-sprung-same and trap-sprung-race PASS on every run since 11-20, last batch-1219-1034; =0 off; with StatePipe) traps are world state the server decides (docs/design/traps.md):
//                   every trap trigger near our player (a TrapTriggerBase script: pressure plates, tripwires, ...) has its activation blocked, so
//                   this game's engine never springs a trap on its own; a trigger our player (or an NPC whose AI runs here, or nothing) set off is
//                   told (`trap` class), the server takes the first report once, and every game runs the trigger's activation on its set
//   StatePipeFurn=1 (default on; with StatePipe) an NPC's furniture (sitting, working: TESFurnitureEvent) as a fact told by the game that simulates it
//                   (subject attribution; a replica never tells), applied to its replicas, replayed to joiners. Players' seats stay arbitration's lease
//   StatePipeEquip=1 (default on; with StatePipe) an NPC's right hand (the weapon or spell it holds: TESEquipEvent) as a fact told by the game that
//                   simulates it, equipped on its replicas (added to the replica's own copy if it lacks it), replayed to joiners
//   StatePipeHits=1 (with HitSync) our blows carry an id (`#n`); the server relays a repeat once and every game applies each (by, id) once:
//                   a hit is an event with an id (docs/design/state-pipeline.md, delivery.md row 8). Receiving ids is always on
//   StatePipeCombat=1 (default on, r882; with StatePipe) an NPC's fight as the server decides it, shown in every game: its combat target
//                   (the server's fights' `target` fact), the hostility a crime caused (the server's crime fight's `hostile` fact, the thief its
//                   causer: toward the thief only), the server's blows on players (`npchit`). No game reports any of it (r882: removed)
//   (NpcPuppet: retired r882, r880 category 7, with the server's --npc-puppet: the owner model. A server-driven NPC is the puppet)
//   Brawl=1         BRAWL, our own active-ragdoll layer (Brawl.cpp, docs/design/brawl.md; tuning in [BRAWL]); never with PLANCK loaded
//   StageConform=1  (default on) every game follows the quest ledger (Quests.cpp ConformToLedger, sk/net/StageRule.h): a quest
//                   not at the ledger's latest stage gets it set, or, when this save ran that stage already, its current stage marked
//   ServerBodies=1  (default on) the server's ragdolls drawn here (BrawlBodies.cpp, docs/design/brawl.md "Server ragdolls"): the body stream's poses
//                   drive the actor's own ragdoll bodies every frame (the engine's simulation of it overridden); inert until the server streams a body
//   KnockHold=1     with ServerBodies, a knock-down the server streams stays down in this game until the server's `end`, then gets up at once
//                   (the knock state's still test +0x600DF0 answered from the server's word: Brawl.cpp StillHook, client/src/KnockHoldRules.h)
//   KnockProbe=1    dev probe for ragdoll stage 4: every KnockExplosion call (with its callers) and knock-state change logged (KnockProbe.cpp)
//   DeathRagdoll=1  a server death in this game is the engine's own kill with an instant ragdoll (KillImpl ragdollInstant), not KillImmediate
//                   (whose corpse's ragdoll is not in the world: batch-1120-0736, the puppets' Orgnar waited, never drawn)
//   BoneWrite=1     with ServerBodies, the bones of a body the server streams are where the stream says: their locals rewritten after the
//                   engine's ragdoll driver (the node write +0xB269D7 -> +0xB3C260 in the graph's post-physics: Brawl.cpp BoneHook, BoneWriteRules.h)
//   ServerGifts=1   (default on) what our player gives an NPC in the GiftMenu is told to the server (`shieldkin.gift gave`); the server's
//                   fact (`held <npc> <base> <n>`: the NPC holds at least n) is mirrored by every game and replayed to joiners (Gifts.cpp, gifts.rs)
//   ServerShouts=1  (default on) our player's shout (the word the game fired, the aim) is told to the server (`shieldkin.voice shout`), which
//                   decides outside its sim what the word's cone strikes (the Clear Skies fog walls, the NPCs it knows), runs the scripts it
//                   reached (OnHit, OnMagicEffectApply) and tells every game (Sim.cpp; server-rs voice.rs, --no-server-shouts). The game
//                   still fires its own word (its effects and sound); inside the sim's region the sim's hold-back path fires it instead
//   PlayerReports=1 (default on) our player's own casts (a spell that is not a shout's word: `shieldkin.player cast <SPEL>`) and skill-ups
//                   (`shieldkin.player skill <actor value> <level>`, the 18 skills polled once a second) are told to the server, whose story
//                   decides: OnSpellCast on the player's scripts, the Story Manager's SKIL event (Sim.cpp; server-rs playerin.rs)
//   StreamCastTold=1 (r979, 12-23, default on; with PlayerReports) a concentration spell (Flames, Sparks) a hand's caster runs is told as our cast when
//                   the engine raised no cast event for it: the server refuses the strikes of a spell it was told no cast of (Sim.cpp, CastRules.h)
//   ArrowShotTold=1 (r979, 12-23, default on; with PlayerReports) our player's released arrow is told (`shieldkin.player shot <WEAP> <AMMO> <power>`),
//                   which the server checks an arrow's strike against once SK_ARROW_RELEASE=1 (Sim.cpp; server-rs strikes.rs)
//   ServerSummons=1 (r979, 12-23, default on) a creature the server conjured for a player (`shieldkin.fight summoned`): this game's own copy of it is put
//                   away, the server's is the one shown (Harm.cpp, SummonRules.h; needs PuppetNoLocalHarm). 0: the caster sees two
//   SummonIsAlly=1  (r1008, 12-24, default on) that server's creature is no foe in this game: not the party's (statepipe::PartyFoe, so the bots' eyes and
//                   our blows' foe flag), and its copy is put in the player's faction (Harm.cpp; needs PuppetNoLocalHarm). 0: every game calls it hostile
//   DismissedNotFoe=1 (r1008, 12-24, default on) a body on its way out (disabled, its 3D not down yet) is not told to the server as an unknown foe
//                   (EncounterRules.h UnknownFoeTold; needs UnknownFoeReport). 0: each familiar the server takes away is reported by every game
//   FightKnock=1    (r979, 12-23, default on) a foe the server's fight knocks down (Unrelenting Force's third word) falls here by the engine's own knock-down,
//                   held down for the server's seconds (BrawlBodies.cpp, FightKnockRules.h; needs PuppetNoLocalKnock and KnockLiftInCall). 0, and any
//                   game without the knock hook (flat): the stagger every game is told. Never on a player's body
//   HandsInMenus=1  the player's floating hands, not the controller models, while a menu is open (MenuHands.cpp, docs/re/VRHANDS.md): cosmetic,
//                   this player's own view only; the hands track the controllers and the laser stays
//   UnpausedMenus=1 (default on since the gym proved it, batch-1117-1815: menu-held-door PASS, gate off FAIL) in a multiplayer game (co-op or the Realm)
//                   the inventory, container, barter, gift, magic, favourites, tween, journal, sleep/wait, training and console menus,
//                   and any message box but the party vote's, do not pause the game: the world, the other players and our client go on
//                   under them (Menus.cpp, client/src/MenuPauseRules.h's table, docs/design/unpaused-menus.md). Lockpicking, the map and
//                   the stats menus and the book keep pausing. Off, every menu pauses as the engine has it (the menu pass still runs our queues)
//   (VoteSlow: productionized by r760, no key any more: the server's slow vote hold (the campaign's vote_pause=slow, server-rs pause.rs)
//                   is always shown as the slow hold: while the party votes this game slows to the server's factor (the engine's global time
//                   multiplier; head and hand tracking stay real time), dims slightly ([Vote] HoldDim=0.5, 0 = off), offers no activate or
//                   attack, and the vote's box does not pause the game (Vote.cpp, docs/design/unpaused-menus.md). On by default since
//                   batch-1118-1312 (vote-slow-hold), in every canary since; its off path, the slow hold shown as the old hard pause, is gone)
//   (PuppetSeatHeld: round 463, productionized by r760, no key any more: a puppet's seat is the server's, applied as a puppet (PuppetSeat.h,
//                   Npcs.cpp): a furniture change at its server tick + 6 ticks, a change reversed before then never seen, and no unrestrained
//                   window for an entry that waits or cannot start (npc-place-inn 12-07: a 50 ms unseat/reseat blip let every game drop
//                   Orgnar's chair). npc-place-inn PASS with it in every canary from 12-08 to build 438; its off path, the change applied at
//                   once and the activation's window, is gone)
//   NoLocalAi=1     (r847, default on; CLAUDE.md's hard rule) this game never runs a character, even if the server erred: from its first frame in a
//                   session every loaded actor but our player and the players' bodies is held (restrained, DoNothing, no fight) whether or not
//                   the server has named it; nothing is ever released to local AI (a stream that stops, kNpcOwned, an unridden horse); Npcs.cpp
//                   HoldUnspoken, PuppetRules.h HoldsUnspoken, until the player leaves co-op on purpose (InCoop). 0 only to compare with the old client in a test.
//   PuppetNoLocalHarm=1 (default on; off is the emergency switch) the engine's own hits never change the health of, or kill, a puppet (the server's
//                   NPC, a spawn FE..., another game's owned NPC) or another player's body, except a puppet by our player's own blow (HitSync
//                   reads it); a puppet's or a body's engine hit on a local actor does nothing; a story NPC never dies by a local actor; the
//                   server's health of its foes (`shieldkin.fight hp`) is shown on their copies (Harm.cpp, PuppetRules.h HitHarm,
//                   docs/design/coop-combat.md section 8; grudge-ambush: the server's archer killed in all three games by local soldiers)
//   (TalkSeatedPuppet: productionized by r760, no key any more: a conversation with a puppet (the server's NPC or another game's replica)
//                   that sits or sleeps in a furniture left to talk ("Must Exit to Talk": the Greybeards' meditation seats, the HH beds)
//                   opens and ends with it seated, as every game shows it (Talk.cpp MustExitThunk, PuppetRules.h MustExitAnswer);
//                   stall-mq204-40-talk PASS with it on build 434, batch-1214-0746/54b2b3c6, failing without it on 432 and 0ca408aa)

namespace shieldkin::gates
{
	struct Set
	{
		bool serverEnableHold{};  // 12-14: an attached cell's own scripts can undo a server-switched light
		bool serverEnableHoldKeep{ true };  // (r902) ServerEnableHold's hold lasts while the server's value stands, not only kApplyEcho
		bool enableLastWins{ true };  // (r1047) an Enable that a later queued Disable of the same thing undoes is not sent (CommandBudget.h DropSuperseded)
		bool storyEnableStale{ true };  // (r1095) a queued story Enable of a thing the server has told off since is not sent (CommandBudget.h StaleEnable)
		bool scriptOpenLatent{ true };  // (r1095) a script's own SetOpen is a slow call of its own thing (CommandBudget.h WithScriptOpen)
		bool enablePutSeen{ true };     // (r1095) an enable fact's put-on is read back at once (sk/net/StatePipe.h TriesAfterPut)
		bool actorDisableHold{ true };  // (r1002) a character the ledger has disabled stays off here (EnableHoldRules.h)
		bool denyPutsBack{ true };      // (r1002) a refusal puts the ledger's value back for the classes not shown at once, too
		bool bodyDoorPutBack{}, bodyUsesNoDoor{};  // (r843)
		bool doorPutBackWhole{}, doorStalledSwing{};  // (r1045)
		bool doorSwingSince{};  // (r1126)
		bool menuPassFacts{};   // (r1126)
		bool doorLedgerWins{};  // (r1126)
		bool leveledPickGridCalm{};  // (r1126)
		bool leveledPickSeesLoad{};  // (r1126)
		bool holdEndsAdoption{};     // (r1126)
		bool seatEndsRide{}, seatInstantIdle{}, seatQuickIdle{};  // (r1126)
		bool refusedDeathPutBack{};  // (r940)
		bool deathWordKnown{};       // (r967)
		bool flyGraphOwn{ true };  // (r969)
		bool questReportRuns{ true }, questStopEndsRetry{ true };  // (r960)
		bool noHostWords{};  // (r940)
		bool ownTrapSetup{ true };
		bool phantomScriptServer{ true };  // (r1063)
		bool storyScriptsServer{ true };   // (r1065)
		bool goodbyeSaid{ true };          // (r1088)
		bool talkOverLastLine{ true };     // (r1092)
		bool serverStartKept{ true };      // (r1088)
		bool storyScriptsEveryQuest{ true };  // (r1085)
		bool stagePutBackNow{ true };      // (r1085)
		bool ownGraphEventsStop{ true };   // (r1082)
		bool worldEffectOnDone{ true };    // (r1082)
		bool stageShown{ true };           // (r1063)
		bool aiShows{ true }, aiShowBolts{ true }, aiShowAmmo{ true }, aiShowBow{ true }, innWallsServer{ true }, hitDrawPower{ true }, noLocalAi{ true }, awayNoAi{ true }, awayMovesTemp{ true }, unloadedCrossesAtOnce{ true }, aimedNoLocalAi{ true }, fightLiftInCall{ true }, seatLiftInCall{ true }, seatMarkerFromServer{ true }, seatLeaveEnds{ true }, knockLiftInCall{ true }, serverSummons{ true }, summonIsAlly{ true }, dismissedNotFoe{ true }, knockLiftByEngine{ true }, aiShowSpawns{ true }, puppetTargetFixed{ true }, puppetFightHolds{ true }, puppetStopRefused{ true }, puppetUnloadStops{ true }, yieldIsServers{ true }, stopBurstValve{ true }, puppetNoProcess{ true }, puppetNoPick{ true }, puppetNoEvaluate{ true }, puppetNoBlocked{ true }, puppetSlotsHeld{ true }, puppetHeldAcrossLoad{ true }, puppetHeldAcrossSwap{ true }, freshTakenByAnyHold{ true }, puppetHeldFirstFrames{ true }, holdIsOurs{ true }, puppetServerMade{ true }, serverMadeShown{ true }, refuseOwnMade{ true }, adoptAliasHolder{ true }, storyMadeSpawns{ true }, furnHeldUntilNamed{ true }, castInDigest{ true }, spawnsInDigest{ true }, digestStamps{ true }, unresolvedLoud{ true }, fightHpHeld{ true }, equipServerMade{ true }, regionServerMade{ true }, puppetIdleStopRetry{ true }, puppetQueuedTalkDropped{ true }, puppetLookServer{ true }, puppetSeatAtMarker{}, hitSync{}, doorLocks{}, downedClamp{}, questGive{}, netIds{}, storyGrants{}, arbitration{}, personalLoot{}, loadouts{}, brawl{}, worldClock{}, grudges{}, avatarHardening{}, deathRelay{}, delivery{}, npcEdges{}, holdOrders{}, corrections{}, statePipe{}, statePipeAct2{}, statePipeItems{}, statePipeFurn{}, statePipeEquip{}, statePipeHits{}, statePipeCombat{}, statePipeTraps{}, simPredict{}, serverBodies{}, knockHold{}, boneWrite{}, deathRagdoll{}, knockProbe{}, puppetNoLocalKnock{}, rock{}, recover{}, animBoneWrite{}, linkBlend{}, bodyTrace{}, serverMelee{}, serverShouts{}, playerReports{}, streamCastTold{ true }, arrowShotTold{ true }, fightKnock{ true }, serverGifts{}, stageConform{}, handsInMenus{}, unpausedMenus{}, puppetNoLocalHarm{}, bodyNoAssault{}, townCalm{}, storyKeep{}, partyTravel{}, getupGlide{}, getupFeet{}, recoverPlace{}, getupHold{}, recoverHold{}, reactOnServer{}, getupFrame{}, syncMark{}, sceneFragsServer{}, hostNpcDoorsOwnOnly{}, npcSeatEntry{}, storyFoesServer{}, puppetSafeWarp{}, hostSkipsServerNpcs{}, ownEncountersStop{}, ownQuestStartsStop{}, blockStealAlarm{}, blockTrespassAlarm{}, blockEngineBarks{}, blockPickpocketRoll{}, noSeatInCombat{}, noUndrawnAssault{}, holdStoryFurniture{}, saveBountyGuard{}, replicaAlarmGuard{}, replicaCrimeCalm{}, replicaGuardCalm{}, serverPhantomsOnly{}, unloadedAtServer{}, deadStayDead{}, nameBaseGuard{}, ownDialogueHold{}, riderPathGuard{}, awayAtServer{}, ownSpawnQuestsStop{}, unknownFoeHarm{}, questStartRelax{}, playerAddDirect{}, ownFightStop{}, holdEnables{}, unshownReport{}, questCarry{}, unknownFoeReport{}, hitPartyWord{}, deathLedgerOwns{}, storyRestraint{}, swingSeesAll{}, talkPartyWord{}, foesHereOnly{}, leveledPick{}, leveledPickSafeBase{}, leveledPickEngineBuild{}, leveledPickInFight{}, leveledPickSettle{}, leveledPickBare{}, leveledPickAway{}, leveledPickHoldsDown{}, leveledPickBuildDown{}, leveledPickRecheck{}, viaFarOnly{}, createdAliasTakes{}, enableFadeLightGuard{}, partyLand{}, talkRuntimeAlias{}, talkOwnBranch{}, talkStageFirst{}, bountyRerunConform{}, awayHold{}, playerGetUp{}, headFacts{ true }, equipHands{}, questItemCounts{}, partyMarks{}, act2Settle{}, scanRebaseline{}, activatorFacts{}, flyState{}, serverScenes{}, flyerSight{}, commandBudget{}, commandPerRef{}, seatLoadSettle{}, comingFact{}, galeEyes{}, openOnAttach{}, rideSeatFromServer{}, cartKeyframed{}, rideOwnHide{}, rideOwnBring{}, rideOwnFirstSeat{}, rideSeatJumpOnce{}, crimeBlowTold{}, serverFightWord{}, gateGuide{}, serverTick{}, gateMarker{}, playerUseInput{}, animFacts{}, upOnLoad{}, voteDropDead{}, greetTakesPlayer{}, moveDiagGuard{}, setupPutBack{}, ownSetupScriptsStop{}, ownRackTriggersStop{ true }, ownEventScriptsStop{ true }, ownUseScriptsStop{ true }, holdsKeepStore{}, controlsReportStored{}, puppetTeleportSnap{}, gateHereByRole{}, doorFactDirect{}, worldEffectsAfterLoad{}, kindsDigest{}, provokeTold{ true }, talkServerMade{ true }, pressServerMade{ true }, pressFromEvent{ true }, giftServerMade{ true }, lootServerMade{ true };
		bool toldUseNotOurs{ true };  // (r992)
		bool roomAttachQueued{ true };  // (r1142)
		bool setPieceP3{ true };  // (r1022)
		bool ownMadeServerWord{ true }, ownMadeByList{ true };  // (r1030)
		bool ownMadeExtra{ true };  // (r1043)
		bool ownMadeFoundAlias{ true };  // (r1124)
		bool ownMadeAwaitsWord{ true }, newServerNewStages{ true }, spawnsNeedServer{ true };  // (r1060)
		bool newServerNewWorld{ true }, spawnOneReach{ true }, spawnsByCell{ true };  // (r1033; spawnsByCell on since build 468)
		bool spawnsCellReload{ true }, spawnsMadeOrWait{ true }, spawnsCellsWorld{ true };  // (r1079)
		bool spawnsAtPresent{ true };  // (r1091)
		bool spawnsLostAll{ true };  // (r1100)
		bool corpsePlace{ true };  // (r1098)
		bool corpseMoveShown{ false };  // (coordinator, 12-28)
		bool  corpseHold{ true };  // (r1177)
		float corpseHoldBound{ 50.0f }, corpseHoldDrop{ 110.0f };  // (r1177)
		int   corpseHoldTries{ 5 };  // (r1177)
		bool livingPlace{ true };  // (r1100)
		bool placeByCell{ true };  // (r1055)
		bool gridLineNoHold{ true };  // (r1150)
		bool marksNewRun{ true }, tripsFromParty{ true };  // (r1093)
		bool newRunForgets{ true };  // (r1097)
		bool safeActorMove{ true };  // (r1069)
		bool rotorByWord{ true };  // (r1000)
		bool solvedByWord{ true };  // (r1005)
		bool knockLiftEveryPass{ true }, knockReaskUntaken{ true };  // (r1071)
		bool grantLands{ true }, scriptArgTypes{ true };  // (r994)
		float holdDim{ 0.5f };  // [Vote] HoldDim: the slow hold's dim/desaturate strength (0 = off, 1 = the vanilla modifier's full look)
		float holdVignette{ 0.4f };  // [Vote] HoldVignette: the slow hold's edge darkening, the VR comfort pass (0 = off; 1 = up to the eye's edges, never inside: VoteHoldRules.h)
	};

	inline const Set& Get()
	{
		static const Set s = [] {
			constexpr auto ini = "Data/SKSE/Plugins/ShieldKin.ini";
			Set            g;
			g.hitSync = GetPrivateProfileIntA("Experimental", "HitSync", 1, ini) != 0;
			g.doorLocks = GetPrivateProfileIntA("Experimental", "DoorLocks", 0, ini) != 0;
			g.downedClamp = GetPrivateProfileIntA("Experimental", "DownedClamp", 1, ini) != 0;
			g.questGive = GetPrivateProfileIntA("Experimental", "QuestGive", 0, ini) != 0;
			g.netIds = GetPrivateProfileIntA("Experimental", "NetIds", 1, ini) != 0;
			g.storyGrants = GetPrivateProfileIntA("Experimental", "StoryGrants", 1, ini) != 0;  // (r966, 12-22) default 1: a story gift comes from the server's ledger, once, until this game acks it; 0: the story's bare engine call
			// (r880, 12-20: default ON, =0 off; r877's census) a contested pickup, container, activator, seat, talk or plant waits for the
			// server's one grant (Arbitration.cpp); off = each game applies its own player's use first-come. Proof at ship + this key:
			// item-take PASS (builds 449/450, batch-1218-0926), race-item, race-questshare-take (batch-1219-1004/98047307), sc-item-* x4
			// (batch-1219-0919), stall-mq103-100-take, personal-* (batch-1219-0853). The sim game's use_of (simgame/arb.rs) follows
			g.arbitration = GetPrivateProfileIntA("Experimental", "Arbitration", 1, ini) != 0;
			g.personalLoot = GetPrivateProfileIntA("Experimental", "PersonalLoot", 1, ini) != 0;
			g.grudges = GetPrivateProfileIntA("Experimental", "Grudges", 0, ini) != 0;
			g.worldClock = GetPrivateProfileIntA("Experimental", "WorldClock", 1, ini) != 0;  // (r874, 12-20: ON with the server's clock, seeded from the start saves)
			g.loadouts = GetPrivateProfileIntA("Experimental", "Loadouts", 0, ini) != 0;
			g.brawl = GetPrivateProfileIntA("Experimental", "Brawl", 0, ini) != 0;
			g.avatarHardening = GetPrivateProfileIntA("Experimental", "AvatarHardening", 0, ini) != 0;
			g.bodyNoAssault = GetPrivateProfileIntA("Experimental", "BodyNoAssault", 1, ini) != 0;
			g.deathRelay = GetPrivateProfileIntA("Experimental", "DeathRelay", 1, ini) != 0;
			// (r880, 12-20: default ON, =0 off; r877's census) the game side of delivery (docs/design/delivery.md: the timeline's stamps,
			// events held until applicable, the resume outbox); the server's half is on by default (main.rs `delivery: true`), so off kept the
			// never-drop rule one way only. Proof at ship + this key: delivery-death-elsewhere PASS batch-1219-1047/98047307-1 (alone),
			// delivery-door-open-elsewhere (+DoorFacts) -2, delivery-chest-elsewhere (+Arbitration) batch-1219-1034-2. delivery-door-elsewhere
			// is red with DoorLocks=1 (a game's papyrus Lock shared as a fact: the old DoorLocks path ship does not run), not Delivery's
			g.delivery = GetPrivateProfileIntA("Experimental", "Delivery", 1, ini) != 0;
			g.npcEdges = GetPrivateProfileIntA("Experimental", "NpcEdges", 0, ini) != 0;
			g.setPieceP3 = GetPrivateProfileIntA("Experimental", "SetPieceP3", 1, ini) != 0;  // (r1022, 12-24: Helgen's block: the server's word on a player's seat, SeatRules.h)
			g.aiShows = GetPrivateProfileIntA("Experimental", "AiShows", 1, ini) != 0;  // (r871: the server AI's ShieldKin.Show, Quests.cpp ShowAi)
			g.aiShowBolts = GetPrivateProfileIntA("Experimental", "AiShowBolts", 1, ini) != 0;  // (r891: a server-cast spell's bolt drawn, Quests.cpp ShowAi)
			g.aiShowAmmo = GetPrivateProfileIntA("Experimental", "AiShowAmmo", 1, ini) != 0;  // (r996, 12-24: the server's named arrow drawn, Quests.cpp ShowAi)
			// (r1144, 12-29) the inn's back walls in Helgen are on and off as the server says, never held off by this game (InnWallRules.h). Default 1; 0: as before
			g.innWallsServer = GetPrivateProfileIntA("Experimental", "InnWallsServer", 1, ini) != 0;  // (r1144, 12-29)
			g.aiShowBow = GetPrivateProfileIntA("Experimental", "AiShowBow", 1, ini) != 0;  // (r996, 12-24: the server's named bow in the hand for a draw)
			g.hitDrawPower = GetPrivateProfileIntA("Experimental", "HitDrawPower", 1, ini) != 0;  // (r891: an arrow's draw on the hit line, Coop.cpp)
			g.holdOrders = GetPrivateProfileIntA("Experimental", "HoldOrders", 0, ini) != 0;
			g.corrections = GetPrivateProfileIntA("Experimental", "Corrections", 0, ini) != 0;
			g.statePipe = GetPrivateProfileIntA("Experimental", "StatePipe", 1, ini) != 0;
			g.statePipeAct2 = GetPrivateProfileIntA("Experimental", "StatePipeAct2", 0, ini) != 0;
			g.statePipeItems = GetPrivateProfileIntA("Experimental", "StatePipeItems", 1, ini) != 0;  // (r873, 12-20: ON; sc-item-* x4 PASS since 12-07, last batch-1219-0919)
			g.statePipeFurn = GetPrivateProfileIntA("Experimental", "StatePipeFurn", 1, ini) != 0;
			g.statePipeEquip = GetPrivateProfileIntA("Experimental", "StatePipeEquip", 1, ini) != 0;
			g.statePipeHits = GetPrivateProfileIntA("Experimental", "StatePipeHits", 0, ini) != 0;
			// (r882, 12-20: default ON, =0 off) the pipeline's combat half: apply the server's kTarget/kHostile facts (its fights' targets,
			// its crime rules' hostility: fights.rs, SK_SERVER_HOSTILE_FACTS), its npchit blows and the no-rest mirror. The report half (this
			// engine telling an NPC's target, hostility and blows; r880: "needs server work") is removed: the server decides combat
			g.statePipeCombat = GetPrivateProfileIntA("Experimental", "StatePipeCombat", 1, ini) != 0;
			g.statePipeTraps = GetPrivateProfileIntA("Experimental", "StatePipeTraps", 1, ini) != 0;  // (r873, 12-20: ON; trap-sprung-same/-race PASS 19x since 11-20, last batch-1219-1034)
			g.noLocalAi = GetPrivateProfileIntA("Experimental", "NoLocalAi", 1, ini) != 0;  // (r847)
			// the sim protocol (Sim.h): on by default; inert until the server drives an entity
			g.simPredict = GetPrivateProfileIntA("Experimental", "SimPredict", 1, ini) != 0;
			// the server's ragdolls (BrawlBodies.h): on by default; inert until the server streams a body
			g.serverBodies = GetPrivateProfileIntA("Experimental", "ServerBodies", 1, ini) != 0;
			// a server knock-down gets up on the server's `end` in every game (the still-test hook, KnockHoldRules.h); on since
			// sim-ragdoll-knock PASSED with 3 games (batch-1120-0736: get-up 0.01-0.03 s after the end)
			g.knockHold = GetPrivateProfileIntA("Experimental", "KnockHold", 1, ini) != 0;
			// a server-streamed body's bones are written from the stream after the engine's ragdoll driver (Brawl.cpp BoneHook,
			// client/src/BoneWriteRules.h); on since sim-ragdoll-knock PASSED with 3 games (batch-1120-0736: mean 0.80, max 2.1 units)
			g.boneWrite = GetPrivateProfileIntA("Experimental", "BoneWrite", 1, ini) != 0;
			// a server death in a puppet game is the engine's own kill with an instant ragdoll (KillImpl, ragdollInstant), so the
			// corpse's ragdoll is in the world for the server's death stream to drive (Sim.cpp); on since sim-ragdoll-kill PASSED with
			// 3 games (batch-1120-1035: pose mean 0.04 killer / 0.00 puppets; the death and kill credit once in every game)
			g.deathRagdoll = GetPrivateProfileIntA("Experimental", "DeathRagdoll", 1, ini) != 0;
			// dev probe (ragdoll stage 4): every KnockExplosion call and knock-state change logged, "!knockprobe <spell>" (KnockProbe.cpp)
			g.knockProbe = GetPrivateProfileIntA("Experimental", "KnockProbe", 0, ini) != 0;
			// a server-run actor is knocked down here only by the server (KnockHoldRules.h OnLocalKnock; the KnockExplosion
			// entry hook): default 0 until ragdoll-shout-knock passes with it twice
			// (r880, 12-20: default ON, =0 off; r877's census, "built but off") passed twice at ship + this key alone:
			// ragdoll-shout-knock + -race batch-1219-1025/98047307-1, ragdoll-shout-knock batch-1215-2136. Off = this game's engine
			// knocks a server-run actor down by itself (Unrelenting Force: the MQ105 trials, proof-shout-force). The hook is VR-only
			// (KnockProbe.cpp Install): flat games keep the engine's path until it is read there
			g.puppetNoLocalKnock = GetPrivateProfileIntA("Experimental", "PuppetNoLocalKnock", 1, ini) != 0;
			// (r882) Flinch retired (r880 category 7: each game read the hit itself); Rock below is the one source of a flinch
			// the server's Rock (sk-sim impact::rock, event 20): a blow that leaves a server-run actor standing is drawn the
			// same on every screen from the server's numbers alone (its bearing, the struck body's speed change, the recovery
			// step): the upper spine's flinch and, with a step, the engine's stagger clip. The one source of a server-run
			// actor's flinch (the hit's kind no longer sizes one). Cosmetic; on by default (headless: flinch_test)
			g.rock = GetPrivateProfileIntA("Experimental", "Rock", 1, ini) != 0;
			// round 25 (docs/design/ragdoll.md "Round 25"): a recovering body (a blow the server says he keeps his feet through, sk-sim
			// recover.rs) is drawn over the actor's animation with KnockHoldRules.h RecoverWeight instead of the engine's ragdoll. Needs
			// the server's --ragdoll-recover; default 0 until a gym run shows it (an old client would ragdoll the actor)
			g.recover = GetPrivateProfileIntA("Experimental", "Recover", 0, ini) != 0;
			// round 28 (docs/design/ragdoll.md "Round 28"): the streamed-bone rewrite also in the animation's own node writes (Brawl.cpp
			// AnimBoneHook at +0xB26DAD, the generated pose, and CachedBoneHook at +0xB2AAF0, the pose kept on a frame the graph does
			// not regenerate). Without them a rewrite shows only on a ragdoll-owned graph (BoneHook): on a standing, animated actor the
			// Rock's flinch turns were never drawn. On by default since batch-1125-1923 (d7b34cc4): every game in the 13-scene set
			// logged "bodies: flinch drawn" with posed > 0, written = posed, 0 missed; the 10 non-review scenes 10/10 PASS
			g.animBoneWrite = GetPrivateProfileIntA("Experimental", "AnimBoneWrite", 1, ini) != 0;
			// the entry blend: at a server knock-down's link-up the drawn bones go from this game's animation pose to the
			// server's stream over its first 0.15 s of server time (KnockHoldRules.h LinkWeight; knock_hold_test). Cosmetic,
			// converges on the stream; on by default
			g.linkBlend = GetPrivateProfileIntA("Experimental", "LinkBlend", 1, ini) != 0;
			// the sync trace: a server body's drawn and streamed bones every 0.05 s from its stream's start to 6 s after
			// its hand-back (tools/linux/gym/ragdoll_sync.py); log only, on by default
			g.bodyTrace = GetPrivateProfileIntA("Experimental", "BodyTrace", 1, ini) != 0;
			// the hand-back glide: when the engine's get-up ends, the puppet takes the actor from where the get-up stood him
			// to the server's place over ~0.75 s instead of warping him there (KnockHoldRules.h GlideLeft; knock_hold_test).
			// Cosmetic; on by default
			g.getupGlide = GetPrivateProfileIntA("Experimental", "GetUpGlide", 1, ini) != 0;
			// round 32 (docs/design/ragdoll.md "Round 32"): through the engine's get-up clip (knock state 6) the drawn pose is lowered
			// until its lowest foot or knee rests on the floor under his place (BoneWriteRules.h FloorContact; bone_write_test): the
			// hovering get-up. Cosmetic, each game its own drawn pose on its own floor; default 1 since round 38 (rounds 36-38 runs with it on: 11/13, the two review scenes' sync bounds as on main)
			g.getupFeet = GetPrivateProfileIntA("Experimental", "GetUpFeet", 1, ini) != 0;
			// round 33 (docs/design/ragdoll.md "Round 33"): a recovery's world targets are put in the model frame at his place this
			// frame, not the graph's stored worldFromModel (graph+0x148), which on an animated actor can be a step behind: the
			// whole drawn body ran 12-29 units ahead of the stream for 0.15 s (batch-1125-2220, entry @2044, host and Bjorn).
			// BoneWriteRules.h AtPlace; bone_write_test. Default 0 until a gym run shows it (the frame's gap is logged either way)
			g.recoverPlace = GetPrivateProfileIntA("Experimental", "RecoverPlace", 0, ini) != 0;
			// round 36 (docs/design/ragdoll.md "Round 36"): from the server's `end` until this game's engine starts its get-up clip, the
			// engine's ragdoll bodies are held at the stream's last pose, at rest, so every engine chooses its get-up (heading, clip) from
			// the server's pose, not from where its own ragdoll fell on to (KnockHoldRules.h HoldLastPose; knock_hold_test). Default 1 since round 38 (batch-1126-0853: get-up side never DIFFERENT); was 0
			// until a gym run's side lines show every game playing the server's clip
			g.getupHold = GetPrivateProfileIntA("Experimental", "GetUpHold", 1, ini) != 0;
			// round 39 (docs/design/ragdoll.md "Round 39"): a recovery's server body drawn at full weight through the hand-back and 0.45 s past
			// it, then faded over 0.3 s by the server tick, so the engine's stagger clip's jump to idle is never drawn (KnockHoldRules.h
			// RecoverWeightHeld; knock_hold_test). Default 1
			g.recoverHold = GetPrivateProfileIntA("Experimental", "RecoverHold", 1, ini) != 0;
			// round 39: an NPC's stagger and recoil from our own blow wait for the server's word, as every other game's do, instead of our
			// prediction 0.28 s earlier (KnockHoldRules.h PlayReactionNow; Sim.cpp ShowCombat). Default 1
			g.reactOnServer = GetPrivateProfileIntA("Experimental", "ReactOnServer", 1, ini) != 0;
			// round 40: the get-up blend's targets put in the frame at his place on the clip's first frame, where the engine's stored
			// frame is the clip's own start (turned 20-170 deg, 30-43 units off): the pop at knock state 6 (BoneWriteRules.h
			// AtDrawFrame). Default 1
			g.getupFrame = GetPrivateProfileIntA("Experimental", "GetUpFrame", 1, ini) != 0;
			// round 40: a capture run's games dim the picture 0.12 s at every whole 15 s of the PC's clock, the composites' sync marks
			// (SyncMarkRules.h; Vote.cpp). Only with [Experimental] GymCapture=1 (batch.py --capture); never in play
			g.syncMark = GetPrivateProfileIntA("Experimental", "GymCapture", 0, ini) != 0;
			g.serverMelee = GetPrivateProfileIntA("Experimental", "ServerMelee", 1, ini) != 0;
			// our player's shouts told to the server, which decides what they strike outside its sim (Sim.cpp; server voice.rs)
			g.serverShouts = GetPrivateProfileIntA("Experimental", "ServerShouts", 1, ini) != 0;
			g.playerReports = GetPrivateProfileIntA("Experimental", "PlayerReports", 1, ini) != 0;
			g.streamCastTold = GetPrivateProfileIntA("Experimental", "StreamCastTold", 1, ini) != 0;  // (r979, 12-23)
			g.serverSummons = GetPrivateProfileIntA("Experimental", "ServerSummons", 1, ini) != 0;  // (r979, 12-23)
			g.summonIsAlly = GetPrivateProfileIntA("Experimental", "SummonIsAlly", 1, ini) != 0;  // (r1008, 12-24)
			g.dismissedNotFoe = GetPrivateProfileIntA("Experimental", "DismissedNotFoe", 1, ini) != 0;  // (r1008, 12-24)
			g.fightKnock = GetPrivateProfileIntA("Experimental", "FightKnock", 1, ini) != 0;  // (r979, 12-23)
			g.arrowShotTold = GetPrivateProfileIntA("Experimental", "ArrowShotTold", 1, ini) != 0;  // (r979, 12-23)
			// our player's gifts to an NPC (GiftMenu) told to the server, whose fact every game mirrors (Gifts.cpp; server gifts.rs)
			g.serverGifts = GetPrivateProfileIntA("Experimental", "ServerGifts", 1, ini) != 0;
			// every game follows the quest ledger, its save ahead or behind (Quests.cpp ConformToLedger, sk/net/StageRule.h)
			g.stageConform = GetPrivateProfileIntA("Experimental", "StageConform", 1, ini) != 0;
			// cosmetic, this player's own view only: on by default
			g.handsInMenus = GetPrivateProfileIntA("Experimental", "HandsInMenus", 1, ini) != 0;
			// menus do not pause a multiplayer game (Menus.cpp): on since the gym proved it (menu-held-door)
			g.unpausedMenus = GetPrivateProfileIntA("Experimental", "UnpausedMenus", 1, ini) != 0;
			// ([Experimental] VoteSlow is gone: productionized by r760, the slow vote hold is Vote.cpp's only showing of the server's slow hold;
			// on since the gym proved it, vote-slow-hold batch-1118-1312 and its repeat, and in every canary since)

			// no local harm to what the server decides (Harm.cpp): on, headless-green (puppet_rules_test); the gym's combat scenes decide it
			g.puppetNoLocalHarm = GetPrivateProfileIntA("Experimental", "PuppetNoLocalHarm", 1, ini) != 0;
			// a crime-faction NPC's hostility to a player only where the party has a fact for it (StatePipe.cpp CalmUnfacted, PartyFoe): on,
			// headless-green (coop_test PartyFoe / CalmUnfactedHostility); batch-1120-0542 leg 1's one-screen Riverwood fight
			g.townCalm = GetPrivateProfileIntA("Experimental", "TownCalm", 1, ini) != 0;
			// a story NPC is never lost (Story.cpp KeepDownTick / the Guardian, sk::net::coop::StoryKeeps / KeepDown; the server's
			// statepipe.rs story_keeps): on, headless-green (coop_test, statepipe a_story_npc_killed_in_a_crime_fight_is_never_dead);
			// batch-1120-1949 leg 1, Gerdur
			g.storyKeep = GetPrivateProfileIntA("Experimental", "StoryKeep", 1, ini) != 0;
			// party travel (Travel.cpp; the server's --party-travel): fast travel and carriages as one server-decided party action; on by default (the off-switch: PartyTravel=0)
			g.partyTravel = GetPrivateProfileIntA("Experimental", "PartyTravel", 1, ini) != 0;
			// scene (SF_) and package (PF_) fragments of a quest the server runs run on the server only, in every game (the world host's too, and
			// its QF_ stage fragments): docs/design/mq-run.md round 33. (r482) Scoped by the quest (PuppetRules.h DropFragment): only a
			// fragment of a quest the server runs is dropped (a package's owner quest, a scene's parent quest); every other quest's runs
			// here. Round 77 ran leg 0 with the old global switch ("the switch works"); the server runs its sim's package ends (main.rs
			// take_package_events). Default 1 (r482, headless: puppet_rules_test DropFragment); 0: every SF_/PF_ runs here unless
			// ServerScenes drops a server scene's SF_.
			g.sceneFragsServer = GetPrivateProfileIntA("Experimental", "SceneFragsServer", 1, ini) != 0;
			// the world host tells an NPC's door use only for an NPC its engine runs (not a replica, not a server puppet), as every other game:
			// mq-run round 35, the world host list (Doors.cpp `hostNpc`). The off-switch restores the host's old "every NPC here" rule.
			g.hostNpcDoorsOwnOnly = GetPrivateProfileIntA("Experimental", "HostNpcDoorsOwnOnly", 1, ini) != 0;
			// (r1032, class AK) an actor sits on the marker of its furniture the server names (the `seatmk` fact; PuppetSeat.h MarkerWord), and
			// waits for the word when it has none yet: this game's engine never picks one. On, headless-green (puppet_seat_test, r1032's server
			// tests, helgen_block_wire.py); 0: the engine's pick, each game its own.
			g.seatMarkerFromServer = GetPrivateProfileIntA("Experimental", "SeatMarkerFromServer", 1, ini) != 0;  // (r1032, 12-25)
			// (r1042, 12-25) default on: a puppet's exit from a furniture its graph never ends (a perched dragon's: Alduin on Helgen's tower held it
			// 14 minutes after the server's release) is ended by the engine's own at-once form on the next ask. `0`: asked the same way for ever.
			g.seatLeaveEnds = GetPrivateProfileIntA("Experimental", "SeatLeaveEnds", 1, ini) != 0;
			// a puppet NPC takes the authority's seat by the engine's own furniture entry (FurnitureEntry.h; an activation never seats an NPC),
			// and its seat is not tried again while the last try's re-restraint is pending: mq-run round 36, npc-place-inn (Npcs.cpp). The
			// off-switch restores the activation every 2 s.
			g.npcSeatEntry = GetPrivateProfileIntA("Experimental", "NpcSeatEntry", 1, ini) != 0;
			// a puppet's placement write never jumps it to a place that may be in a cell not attached here, nor touches it before its
			// character controller exists (PuppetRules.h PlaceRule; mq-run round 40, the host's crash at +0684D0B in a cart horse's
			// queued 3D load). The off-switch writes every frame as before.
			g.puppetSafeWarp = GetPrivateProfileIntA("Experimental", "PuppetSafeWarp", 1, ini) != 0;
			// (r769; r767's finding, build 440 batch-1216-0922, region-ext-mq104-irileth-walk) a puppet whose server place jumps farther than any
			// movement type moves in the time between two of its snapshots (sk/net/Interp.h IsTeleport) is shown as a jump in every game: no
			// interpolated point between the two places, the real motion's speed (never the jump's 324,606 / 649,213), a held copy's walk
			// stopped, and in the jump's frame a copy whose new place PlaceRule holds is written at the jump's near side, the server's last place
			// before it (client/src/PuppetPlace.h; headless: interp_test, tools/test/test_puppet_teleport.py). Default 0 until a gym run proves
			// it; 0: interpolated across the jump, the first point PlaceRule lets through kept with the jump's Speed (before). (r772) The jump
			// is the server's stream's, not the two snapshots a game holds: over a gap (a stall, a loss, the render's restart) only a deer's
			// run (833) more is motion, the near side is kept through the render's restarts and refined when it comes late, and a crossed jump
			// is never crossed back (build 442's PC unit suite: a stall turned the jump into a glide).
			g.puppetTeleportSnap = GetPrivateProfileIntA("Experimental", "PuppetTeleportSnap", 0, ini) != 0;
			// (mq-run round 64, leg 7's two Delphines) a server NPC's copy with no 3D here is put at the server's place (cell and position, the
			// engine's MoveTo for an unloaded reference) and its own package parked, so this game's engine never walks it on its own and the
			// compass follows the server's NPC (PuppetRules.h UnloadedRule, Npcs.cpp PlaceUnloaded; the server's `shieldkin.npc place`).
			// On by default since 2026-12-05: scene unloaded-at-server passed in game (riften-market-by-schedule showed the cost of leaving it off).
			g.unloadedAtServer = GetPrivateProfileIntA("Experimental", "UnloadedAtServer", 1, ini) != 0;
			// (r1124, 12-29, leg 04 on 1eb2e9a3) such a copy the server has taken into another space (a load door) since our last move of it follows at once,
			// not after the 5 s between two moves: MQ104's guards were on no screen for 4.8 s outside Whiterun's gate (PuppetRules.h Crossed).
			// Default 1 (headless: puppet_rules_test); not yet run in a game. 0: it waits, as before.
			g.unloadedCrossesAtOnce = GetPrivateProfileIntA("Experimental", "UnloadedCrossesAtOnce", 1, ini) != 0;  // (r1124, 12-29) default 1; 0: off
			// (mq-run round 69, the Giant 000C97D2 at Pelagia Farm) a dying or dead actor is never restrained: SetRestrained 1 (Actor::SetRestrained
			// +0x5EB970, the console's and Papyrus') sets life state 6 whatever it was, and a puppet's re-restraint 2 s after the server's fight
			// freed it stood the corpse up alive in two games (PuppetRules.h RestrainKeepsLife); and a death this game applied is watched 20 s:
			// back in life state 6 while loaded (a restraint elsewhere), it is killed again and logged (DeathRelay.cpp). Off by default until scene death-server-fight-puppet passes.
			g.deadStayDead = GetPrivateProfileIntA("Experimental", "DeadStayDead", 1, ini) != 0;
			// (mq-run round 69, the host's crash at SkyrimVR.exe+02A771C: docs/re/crash-mq203-guard-crime-dialogue.md) a reference's display name
			// never calls into a freed form through its ExtraLeveledCreature (EngineGuards.h, NameGuard.cpp: one call hook). Off by default until a
			// launch shows it installed and harmless.
			g.nameBaseGuard = GetPrivateProfileIntA("Experimental", "NameBaseGuard", 0, ini) != 0;
			// (mq-run round 77, Bjorn's first-launch crash at SkyrimVR.exe+1116B82: docs/re/crash-rider-path-and-job-graph.md) the movement path
			// arbiter never asks an empty path whether it is usable (EngineGuards.h PathAskable, PathGuard.cpp: one call hook; the engine's own
			// "not usable" branch is taken). On: the install checks the call's bytes and leaves a different build alone.
			g.riderPathGuard = GetPrivateProfileIntA("Experimental", "RiderPathGuard", 1, ini) != 0;
			// (mq-run round 139, leg 8: a game's crash at SkyrimVR.exe+02318D3, docs/re/crash-enable-guard.md) the end of a script Enable's
			// fade-in never writes through the null NiLight of an ExtraLight an actor kept after putting away its torch: the empty ExtraLight
			// is removed first (EngineGuards.h LightFinishRunsAsIs, LightGuard.cpp: one call hook; the install checks the call's bytes and
			// leaves a different build alone). Default 1; 0 is the emergency off-switch.
			g.enableFadeLightGuard = GetPrivateProfileIntA("Experimental", "EnableFadeLightGuard", 1, ini) != 0;
			// (mq-run round 83, stall-mq206-15-read and leg 11) the server's ObjectReference.AddItem on the player (the gym's `give`, a story's
			// AddItem routed to one game) is the native add on this game's player, at once, with its count logged before and after, as
			// Actor.EquipItem on the player already is: twice the server sent it (a netbot sees it) and the world host's pack never held the
			// Elder Scroll, with no line saying why. A leveled list still goes through the VM. 0: the VM's AddItem as before.
			g.playerAddDirect = GetPrivateProfileIntA("Experimental", "PlayerAddDirect", 1, ini) != 0;
			// (mq-run round 327) the server's engine commands: a player lock is sent to the VM the frame it arrives, natives that do not wait go up to
			// 32 a frame without waiting for each callback, the rest one at a time as before (CommandBudget.h). 0: one at a time, each waited for
			// (986 commands took the guests 25-29 s at Helgen's release, rounds 320/323).
			g.commandBudget = GetPrivateProfileIntA("Experimental", "CommandBudget", 1, ini) != 0;
			// (r985, 12-23; CommandBudget.h `Frame`) A slow command on a thing of the world holds only the later commands of that same thing, not
			// everybody's: six animations in Helgen Keep that never ended held every game's queue 30 s. Default 1 (client/test/
			// command_budget_test.cpp); 0: it holds the whole queue, as before. Needs CommandBudget.
			g.commandPerRef = GetPrivateProfileIntA("Experimental", "CommandPerRef", 1, ini) != 0;
			// (r1047, 12-25; CommandBudget.h `DropSuperseded`) An Enable of a thing (not a character) that a later queued Disable of the same thing undoes
			// is not sent: a group the story switched on and off in one moment flickered on every screen (nav-helgen-party-gate, build 467). A
			// Disable is always sent. Default 1 (client/test/command_budget_test.cpp); 0: every one is sent, as before. Needs CommandBudget.
			g.enableLastWins = GetPrivateProfileIntA("Experimental", "EnableLastWins", 1, ini) != 0;
			// (r1095, 12-28; CommandBudget.h `StaleEnable`) A story Enable still queued when the server has told the thing off since is not sent: Helgen
			// Keep's weapon racks stood enabled 4 s on the host's screen (section-00-mq101-160-180, build 473). Default 1 (client/test/
			// command_budget_test.cpp); 0: it is sent, as before. Needs CommandBudget.
			g.storyEnableStale = GetPrivateProfileIntA("Experimental", "StoryEnableStale", 1, ini) != 0;
			// (r1095, 12-28; CommandBudget.h `WithScriptOpen`) default2StateActivator.SetOpen waits for an animation, up to 5 s: it holds its own thing's
			// later commands, not the story's queue. Default 1 (client/test/command_budget_test.cpp); 0: a quick call, as before. Needs CommandPerRef.
			g.scriptOpenLatent = GetPrivateProfileIntA("Experimental", "ScriptOpenLatent", 1, ini) != 0;
			// (r1095, 12-28; sk/net/StatePipe.h `TriesAfterPut`) An enable fact put on and undone before the next frame's look was read as a command that
			// did not take, and waited 5 s for its next try. Read back at once, it is an undo: put back after kPutBackGrace. Default 1
			// (net/tests/statepipe_test.cpp); 0: as before.
			g.enablePutSeen = GetPrivateProfileIntA("Experimental", "EnablePutSeen", 1, ini) != 0;
			// (mq-run round 329, docs/re/crash-anim-file-manager.md "The fourth") a puppet's let-go of a furniture and its seat entry wait
			// kSeatLoadSettle (2 s) after this game first saw the actor's 3D (PuppetRules.h SeatLoadSettled): the host crashed in the
			// AnimationFileManager's job 0.1 s after two just-loaded NPCs were let go. Default 1 (a crash guard that only delays; headless:
			// puppet_rules_test); 0: as before. Not run in game.
			g.seatLoadSettle = GetPrivateProfileIntA("Experimental", "SeatLoadSettle", 1, ini) != 0;
			// (round 439, npc-place-inn 12-07: Delphine seated 98, 98 and 9 units from her furniture in the three games, 95 units apart for
			// 45.9 s) a puppet takes the server's seat at the furniture's marker (PuppetSeat.h): the stream walks it in first (0.75 s at most),
			// no entry from beyond 512 units or another cell, and the entry's frame does not write the stream's place over the marker.
			// Default 1 (headless: puppet_seat_test; the gym's per-seat check judges it); 0: as before. Not run in game.
			g.puppetSeatAtMarker = GetPrivateProfileIntA("Experimental", "PuppetSeatAtMarker", 1, ini) != 0;
			g.playerUseInput = GetPrivateProfileIntA("Experimental", "PlayerUseInput", 1, ini) != 0;  // (r558: our press on an activator is the server's input)
			g.animFacts = GetPrivateProfileIntA("Experimental", "AnimFacts", 1, ini) != 0;  // (r567: the server's `anim` facts shown here, a correction: on)
			g.upOnLoad = GetPrivateProfileIntA("Experimental", "UpOnLoad", 1, ini) != 0;    // (r567: a load that clears our down tells the server, a correction: on)
			g.voteDropDead = GetPrivateProfileIntA("Experimental", "VoteDropDead", 1, ini) != 0;  // (r594: a vote the server no longer stands behind is dropped here, a correction: on)
			g.greetTakesPlayer = GetPrivateProfileIntA("Experimental", "GreetTakesPlayer", 1, ini) != 0;  // (r598: a server-forced greet holds our player, turns them to the speaker and retries the open: on)
			// ([Experimental] JumpSlotFix, r676/r686, is gone: productionized by r732. `!gym jump` on VR always goes to JumpHandler's slot 6, the
			// button's jump (Gym.cpp); the old VR path (CommonLib's ProcessButton, slot 4 there) never jumped.)
			// (r685/r686, Freya's crash at SkyrimVR.exe+115D6EF: docs/re/crash-dragon-movement-diag.md) the engine's unused diagnostic text after
			// a failed movement-configuration match (FUN_14115CB80) is cut to its 260-byte buffers instead of failing strcat_s into a
			// non-continuable exception (a Blood Dragon's 3D load, leg 10): EngineGuards.h SafeCat, MoveDiagGuard.cpp (12 call sites, each
			// checked; a different build is left alone). Default 1: a crash guard that changes nothing while the text fits; 0 is the off-switch.
			g.moveDiagGuard = GetPrivateProfileIntA("Experimental", "MoveDiagGuard", 1, ini) != 0;
			// (r1142, batch-1229-2353 and -0959: three games' crash at SkyrimVR.exe+0C9EBF9 as they entered Bleak Falls Temple,
			// docs/re/crash-room-attach.md) the engine's animated-refs job never changes a room's child list on its own job thread: the move
			// goes on the engine's own queue (EngineGuards.h QueueRoomMove, RoomAttachGuard.cpp: 13 call sites, each checked; a different build
			// is left alone). 1: on; 0: the engine's own answer, as before.
			g.roomAttachQueued = GetPrivateProfileIntA("Experimental", "RoomAttachQueued", 1, ini) != 0;
			// (r744, the weapon racks' enable desync: batch-1214-0204 stall-mq105-10-travel 74 s on Bjorn's screen; -0122, -0300 and 1213-2136
			// the same) a causer-less door, lock or enable change refused as the load's own setup (its cell's script within kLoadSettle of the
			// reference's load, or the save's state seen before the ledger's replay) is put back to the ledger's value (sk/net/StatePipe.h
			// Mirror::SetupUndo, StatePipe.cpp Observe), and an enable whose load already showed the ledger's is held kHold after it as one
			// this game put on (ApplyWants): the rack's trigger disabling it 1.5 s after the load is undone, not left until the cell unloads.
			// Default 0 until the gym shows it (headless: statepipe_test, the statechange matrix's setup-undoes); 0: refused and left (before).
			g.setupPutBack = GetPrivateProfileIntA("Experimental", "SetupPutBack", 0, ini) != 0;
			// (r747, r744 NOTES cause B: batch-1214-0224 stall-mq204-81-activate, 000B39C6 disabled itself and set MQ204 82 in two games' own engines
			// while the server's party gate held it) a trigger volume the server runs alone (its `hold` list at our join, server storytrig.rs
			// `server_alone`: a box whose script sets a stage or switches an enable state) never fires its own copy here for a body the server tests
			// (our player, another player's body, a placed NPC with `pn`): Quests.cpp's TESTriggerEnterEvent / TESTriggerLeaveEvent sink, before the
			// VM's, stops the event (sk/net/StatePipe.h DropOwnTrigger); the server's firing is the one shown (headless: statepipe_test, the
			// statechange matrix's server-trigger). ([Experimental] ServerTriggers is gone: productionized by r760, the sink is always installed;
			// its off path, every game's engine running its own copy, is gone.)

			// (r750, leg 06 batch-1214-0627: Freya's movement and jumping off for good after Iddra's forced greet) the client's own holds of the
			// player's controls (Talk.cpp's forced greet, Vote.cpp's slow hold) go through the engine's ToggleControls arithmetic with storeState
			// on (ControlsRules.h Hold), so a Dialogue Menu's stored copy takes the give-back too. Default 0 until a gym run proves it; 0: the
			// live word alone, as before.
			g.holdsKeepStore = GetPrivateProfileIntA("Experimental", "HoldsKeepStore", 0, ini) != 0;
			// (r750, the same run: Bjorn's six `player controls` divergences were the Dialogue Menu mask's 0xFF mark) the reported controls are the
			// engine's stored copy while one is held, else the live word (ControlsRules.h ReportWord). Default 0 until a gym run proves it; 0: the
			// Dialogue-Menu mask, as before.
			g.controlsReportStored = GetPrivateProfileIntA("Experimental", "ControlsReportStored", 0, ini) != 0;
			// (mq-run round 87, leg 11's Paarthurnax) a story NPC's fight with the party is the server's: one with no crime faction, no fight
			// of the server's, no party fact and no shared cause is no foe of the party here, and in the game that runs its AI its own fight
			// on a player or a body is stopped after 3 s and told to the server (net Coop.h StoryOwnFight / StopsOwnFight). Default 1.
			g.ownFightStop = GetPrivateProfileIntA("Experimental", "OwnFightStop", 1, ini) != 0;
			// (round 87, leg 4's skeever 000DC54E) a story Enable/Disable on a reference not in this game's memory yet is held until it is
			// (HoldOrders' holder, for this family alone) instead of dropped: the ref then loads enabled here as at the server. Default 1.
			g.holdEnables = GetPrivateProfileIntA("Experimental", "HoldEnables", 1, ini) != 0;
			// (round 87) a foe of the server's whose fight has our player in it but that this game cannot show (not in memory, disabled, its
			// 3D not loaded) for 3 s: enabled here when in memory, and told to the server (`unshown`), which never targets our player with it
			// until this game says `shown` (fights.rs unshown). ShowRules.h. Default 1.
			g.unshownReport = GetPrivateProfileIntA("Experimental", "UnshownReport", 1, ini) != 0;
			g.questCarry = GetPrivateProfileIntA("Experimental", "QuestCarry", 1, ini) != 0;
			// (mq-run round 79, leg 9's two Delphines) a server NPC's copy loaded here while the server has it in another space (no batch of it
			// comes here) is put at the server's place (PuppetRules.h AwayRule, Npcs.cpp PlaceAway): this game's engine never walks it about
			// on its own. Leg 9: every game's Delphine walked out of the inn to its own Esbern on the road while the server had her in the inn.
			// Default 1 (headless: puppet_rules_test); 0 is the emergency off-switch.
			g.awayAtServer = GetPrivateProfileIntA("Experimental", "AwayAtServer", 1, ini) != 0;
			// (mq-run round 218, docs/re/crash-queued-character-cell.md: SkyrimVR.exe+02756A9 twice, Delphine) AwayAtServer moves a loaded copy
			// only once its 3D has been loaded here kAwaySettle (5 s), and leaves it to this game's engine for kAwayHoldOff after the engine
			// undid two moves in a row (PuppetRules.h AwayRule/AwayStreak). Default 1 (headless: puppet_rules_test); 0: every 5 s, as before.
			g.awayHold = GetPrivateProfileIntA("Experimental", "AwayHold", 1, ini) != 0;
			// (r904, 12-21; CLAUDE.md's hard rule; build 457's probe savetruth-split-npc: every game's engine walked its Hilde back out of the
			// house the server has her in, and AwayHold left her to this game's engine for 300 s) a server NPC's copy this game does not show
			// has its engine AI off (Actor::EnableAI(false): Actor::Update returns, no package, no low-process walk): a copy with no 3D here
			// and no load on its way, and a loaded copy from the moment AwayAtServer moves it to the server's place; on again when it is
			// shown here (PuppetRules.h AiRule, Npcs.cpp HoldAi). With it the pause after two undone moves is 30 s, never a hand-over.
			// Default 1 (headless: puppet_rules_test); 0: as before (the copy's own package runs it wherever the puppet path does not reach).
			g.awayNoAi = GetPrivateProfileIntA("Experimental", "AwayNoAi", 1, ini) != 0;
			// (r1122, 12-29; leg 01 on g6, batch-1229-0840) AwayAtServer moves this game's own TEMPORARY reference too (one whose home is a grid
			// cell), not only a persistent one: Whiterun's guards 000D0FF7-9, whom the server has upstairs in Dragonsreach, stood frozen at their
			// placed spots in the city on all three screens. (r1126) Only into an interior, with its engine AI off, the grid still for 1 s, and
			// when LivingPlace can show it here again (PuppetRules.h AwayTempReady). Default 1 (headless: puppet_rules_test); 0: left standing
			// there, silenced, as before.
			g.awayMovesTemp = GetPrivateProfileIntA("Experimental", "AwayMovesTemp", 1, ini) != 0;
			// (r904, 12-21; the hard rule's sweep of hand-backs) Avatars.cpp: an NPC whose package aims at a player's body was "handed back to
			// its own packages" (EvaluatePackage: this game's engine choosing one). In a co-op session with NoLocalAi it is given DoNothing
			// instead. Default 1; 0: the re-evaluation, as before.
			g.aimedNoLocalAi = GetPrivateProfileIntA("Experimental", "AimedNoLocalAi", 1, ini) != 0;
			// (r907, 12-21; the hard rule, r904's three OPEN rows) A server command that the engine refuses on a restrained actor (a fight's
			// StartCombat, a seat's entry, a knock-down) used to lift the puppet's restraint for a timed window: 2 s for a fight, up to 4 s for a
			// seat, the whole fall and get-up for a knock-down, each a window in which this game's engine ran the server's NPC (its combat tree,
			// its movement, its get-up). The engine tests the restraint once, at the call's own entry (docs/re/AI.md 26), so the lift now lives
			// inside the call: off before it, back on when it returns, no frame between (PuppetRules.h LiftRule, Replica.h InCallLift).
			// Default 1 each; 0: that command's timed window, as before.
			g.fightLiftInCall = GetPrivateProfileIntA("Experimental", "FightLiftInCall", 1, ini) != 0;
			// (r907, 12-21) the seat's entry (Npcs.cpp: furniture::Enter under Replica.h InCallLift); 0: unrestrained until it sits or 4 s
			g.seatLiftInCall = GetPrivateProfileIntA("Experimental", "SeatLiftInCall", 1, ini) != 0;
			// (r907, 12-21) the knock-down (KnockProbe.cpp CallEngine: the entry hook lifts it for the engine's call); 0: lifted a frame before the
			// ask and put back at the hand-back
			g.knockLiftInCall = GetPrivateProfileIntA("Experimental", "KnockLiftInCall", 1, ini) != 0;
			// (r950, 12-22) the server's shows (a cast, a draw, a bolt) of an actor the server made, found by its NetId (Quests.cpp ShowAi)
			g.aiShowSpawns = GetPrivateProfileIntA("Experimental", "AiShowSpawns", 1, ini) != 0;
			// (r950, 12-22) the lift where the engine's own test (+0x6488A0) says this call does the work, on whatever thread; 0: only on the
			// game thread's id, r907's rule, with which no asked knock-down was taken in build 458 (KnockProbe.cpp WorksHere)
			g.knockLiftByEngine = GetPrivateProfileIntA("Experimental", "KnockLiftByEngine", 1, ini) != 0;
			// (r1071, 12-27: build 470 melee-orgnar, the host's engine never took the server's second knock-down) every pass of an asked knock-down
			// is lifted, not only one the hook's own test calls working (PuppetRules.h LiftsThisPass). Default 1 (headless: puppet_rules_test, with
			// the off case); not yet run in a game. 0: the hook's test decides, as r950
			g.knockLiftEveryPass = GetPrivateProfileIntA("Experimental", "KnockLiftEveryPass", 1, ini) != 0;
			// (r1071, 12-27) an asked knock-down the engine never took is asked again after 0.5 s, three times, not after 2 s: a short fall was over
			// by then (KnockHoldRules.h ReaskAfter). Default 1 (headless: knock_hold_test, fight_knock_test, with the off case); not yet run in a
			// game. 0: 2 s always
			g.knockReaskUntaken = GetPrivateProfileIntA("Experimental", "KnockReaskUntaken", 1, ini) != 0;
			// (r911, 12-21; the hard rule, the gap r907 found; docs/re/AI.md 27) A restrained puppet the server has fighting still had this
			// game's engine choose its combat target every frame: Actor::UpdateCombat (+0x62E570) runs the controller's target selectors
			// (+0x50E7A0) before its life-state test, and StartCombat only adds a target to the combat group's list, so the nearer of two
			// enemies won here whatever the server said. With 1 the selectors are not consulted for a puppet in the combat mirror's list and
			// its controller's target is the server's (Npcs.cpp InstallFightGuards, PuppetRules.h SelectorRule). VR only (a call site); on
			// flat the mirror's once-a-second StartCombat is all there is. Default 1; 0: the engine's selectors, as before.
			g.puppetTargetFixed = GetPrivateProfileIntA("Experimental", "PuppetTargetFixed", 1, ini) != 0;
			// (r911, 12-21) the same update's stop test (+0x50E2E0: no target and not mid-swing is "over", which queues Actor::StopCombat) is
			// not asked for such a puppet: its fight ends when the server's does. Default 1; 0: the engine's test, as before.
			g.puppetFightHolds = GetPrivateProfileIntA("Experimental", "PuppetFightHolds", 1, ini) != 0;
			// (r911, 12-21) Actor::StopCombat (+0x62E790, every engine path that ends a fight: a move to another cell, a bleedout's end, a
			// package, a script) is refused for such a puppet until the mirror drops it; a dead one and the CombatManager's reset (+0x7D3320)
			// pass. Default 1; 0: any caller ends its fight here, as before.
			g.puppetStopRefused = GetPrivateProfileIntA("Experimental", "PuppetStopRefused", 1, ini) != 0;
			// (r1078, 12-27; docs/re/AI.md 41; PuppetRules.h UnloadEndsFight) ... except while this game's engine discards the copy itself
			// (its cell unloads; the call at +0x5B17FF): refused there, its combat group kept a member whose actor is gone, and the engine's
			// combat music crashed on it a frame or so after the load (+0x681253, all three games of combat-continuity-leave). The server's
			// fight is not touched: this game only has no copy of it any more. VR only. Default 1; 0: refused there too, as r911 had it.
			g.puppetUnloadStops = GetPrivateProfileIntA("Experimental", "PuppetUnloadStops", 1, ini) != 0;
			// (r1026, 12-25; docs/re/AI.md 38; PuppetRules.h YieldRuns) The player's yield (+0x6D0E40: the end of a sheathe in combat, and a
			// guard's arrest greeting) is this game's engine ending NPCs' fights by itself, and its guard sweep (+0x7996F0) repeats until
			// each guard's StopCombat has taken it out of the group's list: with PuppetStopRefused that never happens, and the game froze
			// for good (build 463, batch-1225-0526: two of three games on `!atk sheathe` with the watchtower's guards on them). With 1 the
			// yield is not run here while the server has any fight in this game: who stops fighting is the server's to say. VR only (two
			// call sites). Default 1; 0: the engine's yield, as before (with PuppetStopRefused on, only StopBurstValve stands before the freeze).
			g.yieldIsServers = GetPrivateProfileIntA("Experimental", "YieldIsServers", 1, ini) != 0;
			// (r1026, 12-25; PuppetRules.h StopBurstLetsThrough) the valve under PuppetStopRefused for an engine loop not read yet: the 16th
			// refusal of one actor's StopCombat inside 20 ms is let through, once and loudly (`STOP BURST`), so a caller that
			// waits for the stop cannot freeze the game; the mirror's next pass starts the server's fight again. Default 1; 0: every refusal stands.
			g.stopBurstValve = GetPrivateProfileIntA("Experimental", "StopBurstValve", 1, ini) != 0;
			// (r913, 12-21; the hard rule; docs/re/AI.md 28) A restrained server NPC in view was still thought for by this game's engine:
			// no life-state test stands before the AI process update (Actor::Update +0x5DEE70 -> +0x64A7B0 / +0x64B4A0 -> +0x668390), so
			// every frame it ran the parked package's procedure, the draw-or-sheathe rule, the equip rule, the hellos and idle chatter, and
			// every 15 s or game hour the package pick. With 1 that update is not called for a restrained server NPC (Npcs.cpp
			// InstallMindGuards, PuppetRules.h EngineProcesses): what the engine itself does for an actor that is knocked down, talking to
			// the player or on its own DoNothing type. VR only (two call sites). Default 1; 0: the engine's update runs, as before.
			g.puppetNoProcess = GetPrivateProfileIntA("Experimental", "PuppetNoProcess", 1, ini) != 0;
			// (r913, 12-21) the package pick itself (+0x64C170, reached also from a dialogue's start and end, a scene, an alias, a move
			// to another cell) picks nothing for such an NPC: its package stays the one the client parked. Default 1; 0: the engine picks
			// (the client parks DoNothing again within 0.25 s, as before).
			g.puppetNoPick = GetPrivateProfileIntA("Experimental", "PuppetNoPick", 1, ini) != 0;
			// (r913, 12-21) Actor::EvaluatePackage (+0x5E3990: a script, a scene, the console, Enable, the buffered request Actor::Update
			// runs) is refused for such an NPC before it stops the idle and clears the seat the server commanded; the client's own
			// release (replica::Unsilence) passes. Default 1; 0: any caller re-evaluates it here, as before.
			g.puppetNoEvaluate = GetPrivateProfileIntA("Experimental", "PuppetNoEvaluate", 1, ini) != 0;
			g.puppetNoBlocked = GetPrivateProfileIntA("Experimental", "PuppetNoBlocked", 1, ini) != 0;            // (r947)
			// (r962, 12-22; the hard rule; docs/re/AI.md 34) the client's DoNothing lay in the package's run-once slot only and the NPC's story
			// package stayed under it: whatever empties that slot (EndInterruptPackage +0x5EAE90 from a fight's start, an alias fill, a scene's
			// package action, a move to another cell; a process level change) brought it up with no pick, and a reset (+0x64E9D0: over an
			// engine-made package) picks past PuppetNoPick's entry: build 458 showed Hadvar on 000C1F81, Tullius on 000467A2, Orgnar on 000B0D13 in 33 runs. With 1 that reset is refused for a held
			// server NPC, whatever is written into either slot (+0x644510) is DoNothing, DoNothing is put under the run-once slot too, and a
			// restraint lifted for one engine call still counts as held. VR only (two entries). Default 1; 0: as r947 left it.
			g.puppetSlotsHeld = GetPrivateProfileIntA("Experimental", "PuppetSlotsHeld", 1, ini) != 0;
			// (r962, 12-22) a save loaded inside a session puts the save's life state (alive) back on every NPC, but the client went on
			// thinking it held them: 195 of them in 458's runs were this game's own AI for 2 to 17 s. With 1 they are held from the load's
			// start (the mind guards take the alive state for a restraint until our first pass) and restrained again in that first pass.
			// Default 1; 0: as before.
			g.puppetHeldAcrossLoad = GetPrivateProfileIntA("Experimental", "PuppetHeldAcrossLoad", 1, ini) != 0;
			// (r1034, 12-25, class AM; build 465, travel-map-riverwood: the Fox 00105A25 ran on Freya's engine) PuppetHeldAcrossSwap: a character this
			// client itself takes down, rebases, resurrects or shows again stays held from before the first of those calls until the pass that
			// has restrained it with its 3D here: the mind guards count it as held, and it is shown already restrained (PuppetRules.h
			// HeldAcrossSwap, LifeBeforeShown). Default 1; 0: as before.
			g.puppetHeldAcrossSwap = GetPrivateProfileIntA("Experimental", "PuppetHeldAcrossSwap", 1, ini) != 0;
			// (coordinator, 12-25; dev/c467a, batch-1225-1358: vote-slow-hold and melee-orgnar failed on "3 characters of Bjorn's OWN GAME, never
			// named by the server": Orc Hunters the server named and streamed the whole time) FreshTakenByAnyHold: a placed copy of a server-made
			// character is "fresh" until a path of ours restrains it; only the stream's pass said so (spawns::Taken). A name in a list that came
			// while its 3D was up restrained it first (a scene's start is a burst of lists), the stream's pass then found it restrained and never
			// took it, and HoldUnspoken held it for good and said "the server has not named it". With 1 whichever path restrains it first takes it
			// (ServerMadeRules.h TakesFresh), and a held one the lists do have is said as what it is: named, no stream applied here (SaysOfHeld).
			// Default 1 (headless: server_made_rules_test, the off case beside each); 0: as before.
			g.freshTakenByAnyHold = GetPrivateProfileIntA("Experimental", "FreshTakenByAnyHold", 1, ini) != 0;
			// (r1036, 12-25, class AO; the hard rule; docs/re/AI.md 40) PuppetHeldFirstFrames: an actor whose 3D has just come was this game's engine's until
			// the first pass that saw it (it picks a package inside the call that takes the actor to the high list), and one the server has not
			// named stayed the engine's behind its restraint until it did. With 1 the mind guards hold every actor in a session from the first
			// engine call that meets it until our pass has given its word (PuppetRules.h HeldByDefault, FirstMeeting). Default 1; 0: as before,
			// and the line "this game's engine ran .. before our first pass" says each one (the gym fails on it).
			g.puppetHeldFirstFrames = GetPrivateProfileIntA("Experimental", "PuppetHeldFirstFrames", 1, ini) != 0;
			// (r1052, 12-26; the hard rule; HoldWords.h) HoldIsOurs: a story word on a character the server runs never lifts this client's hold of it:
			// SetRestrained is noted, not called (MQ106's SetRestrained(false) had all three engines run Sahloknir for a frame), a Resurrect is run
			// with the guards holding. Default 1 (headless: hold_words_test, the off case beside each); 0: the engine call, as before.
			g.holdIsOurs = GetPrivateProfileIntA("Experimental", "HoldIsOurs", 1, ini) != 0;
			// (r1010, 12-24; the hard rule, class Z; docs/re/AI.md 37) the guards above asked the server's lists for a character's local form id,
			// but the lists have one the server made at run time (a familiar, a fight's wolf) under its NetId: none of them ever held for it,
			// and this game's engine ran it its whole life (build 460b: 60 packages of its own seen, 0 refusals). With 1 it is asked by its
			// NetId, and a copy placed here is the server's from inside the placement itself, before its 3D and its restraint
			// (ServerMadeRules.h). Default 1 (headless: server_made_rules_test); 0: as before.
			// (r1011, 12-24, class Z2) and by every other question of the client (its own arrow or spell, a local knock-down, a blow told, a door
			// used, a seat, a party foe): the one rule IsServers, asked through npcs::IsReplica / IsServerDriven of the actor.
			g.puppetServerMade = GetPrivateProfileIntA("Experimental", "PuppetServerMade", 1, ini) != 0;
			// (r1011, 12-24, class Z2) the way back: the server's word about a character it made (where it looks, whom an NPC fights, a
			// knock-down, whose blow struck us) named it by its NetId, was looked up as a form and dropped (build 460b: 129 look words for
			// such ones, 0 put on; 676 read back for placed ones). With 1 it is found among the spawns (spawns::RefOf). Default 1 (headless:
			// server_made_rules_test); 0: as before.
			g.serverMadeShown = GetPrivateProfileIntA("Experimental", "ServerMadeShown", 1, ini) != 0;
			// (r1012, 12-24; the hard rule, class AA; OwnMadeRules.h) a character this game made for itself (its start save's world encounter, a
			// person a finished quest left behind) is known to no server and no other game: it stood held for ever on this screen only (460b:
			// WEJS21's Hunter and Dog, another pair in each game). With 1 it is put away (disabled) after 2 s, unless a quest of the story may
			// need it; shown again when the player leaves co-op. Needs NoLocalAi. Default 1 (headless: own_made_rules_test); 0: held, as before.
			g.refuseOwnMade = GetPrivateProfileIntA("Experimental", "RefuseOwnMade", 1, ini) != 0;
			// (r1030, 12-25; the hard rule, class AI; OwnMadeRules.h) whether a quest may still need such a character is the server's word
			// (`shieldkin.story over`), not this game's copy of the quest: one only a quest the server has over could have made is put away, a
			// unique one too (463, spawn-check: MQ101's Headsman stood on Freya's screen alone). Default 1 (headless: own_made_rules_test); 0: as before.
			g.ownMadeServerWord = GetPrivateProfileIntA("Experimental", "OwnMadeServerWord", 1, ini) != 0;
			// (r1030, 12-25) which quest made a rolled character is read from the engine's record of the roll and the alias's own leveled list. 0: as
			// before, any quest with a leveled created alias (463: a Thalmor soldier held for the Companions' animal list). Default 1 (headless: the same).
			g.ownMadeByList = GetPrivateProfileIntA("Experimental", "OwnMadeByList", 1, ini) != 0;
			// (r1043, 12-25; the hard rule, class AY; OwnMadeRules.h ExtraOf) a save's leftover of a quest the server runs (467: Freya's save was past
			// MQ101, the server at 300): in no alias here, and the server's own of it is off, dead or has its body here. With 1 it is put away; 0: held for
			// ever, as before. Needs RefuseOwnMade, OwnMadeServerWord and AdoptAliasHolder. Default 1 (headless: own_made_rules_test).
			g.ownMadeExtra = GetPrivateProfileIntA("Experimental", "OwnMadeExtra", 1, ini) != 0;
			// (r1124, 12-29; the hard rule; OwnMadeRules.h AliasKeeps) a quest's alias that only found such a character (Freya's Hunter, taken as
			// "Player Naked"'s spectator) does not keep it: only one that creates its character, or that the server names one by. Needs
			// OwnMadeServerWord. Default 1 (headless: own_made_rules_test); 0: any running quest's alias keeps it, as before.
			g.ownMadeFoundAlias = GetPrivateProfileIntA("Experimental", "OwnMadeFoundAlias", 1, ini) != 0;
			// (r1060, 12-26; the hard rule, class BT; OwnMadeRules.h ServerWords) a word of the server's ends with its link: with none standing, such a
			// character is put away until this server's word is here, then judged at once (469a, lever-pull: Freya's Headsman held 20 s on the last
			// server's stage). Needs OwnMadeServerWord. Default 1 (headless: own_made_rules_test); 0: the last server's word is used, as before.
			g.ownMadeAwaitsWord = GetPrivateProfileIntA("Experimental", "OwnMadeAwaitsWord", 1, ini) != 0;
			// (r1060, 12-26, class BT) a welcome that does not resume our session ends the last server's quest stages: this one tells its own at the
			// join. Default 1 (headless: own_made_rules_test); 0: kept, and followed for every quest this server says nothing of, as before.
			g.newServerNewStages = GetPrivateProfileIntA("Experimental", "NewServerNewStages", 1, ini) != 0;
			// (r1060, 12-26, class BT; SpawnBook.h PlacesNow) the server's characters are given bodies only while a server is there: a save loaded with
			// none brought the last server's back, its dead alive (469a, nav-helgen-keep). Default 1 (headless: spawn_book_test); 0: placed, as before.
			g.spawnsNeedServer = GetPrivateProfileIntA("Experimental", "SpawnsNeedServer", 1, ini) != 0;
			// (r1014, 12-24; the hard rule, class AB; ServerMadeRules.h) a character a quest of the server created is named `FORM@QUEST.ALIAS`; the `@`
			// part was never read, so the server ran MQ101's Headsman and no screen showed him. With 1 the actor this game's own engine holds in that
			// alias is his body: the server's puppet, named by the server's id everywhere. Default 1 (headless: server_made_rules_test); 0: as before.
			g.adoptAliasHolder = GetPrivateProfileIntA("Experimental", "AdoptAliasHolder", 1, ini) != 0;
			// (r1024, 12-25, class AB step D; ServerMadeRules.h StoryBody) a character of a story-event quest, which this game's engine refuses to start, is in
			// no alias here: the server spawns it under its own number (FD......). With 1 that spawn is placed and is its body on this screen. Default 1
			// (headless: server_made_rules_test); 0: the spawn is not taken, so it has no body, as before.
			g.storyMadeSpawns = GetPrivateProfileIntA("Experimental", "StoryMadeSpawns", 1, ini) != 0;
			// (r1033, 12-25, class AL; SpawnBook.h) a welcome that does not resume our session is another server's: the spawns, created characters and
			// alias holds of the one before are forgotten and their bodies taken away. Default 1 (headless: spawn_book_test); 0: kept, and a
			// save's load placed them all again, nobody's (465).
			g.newServerNewWorld = GetPrivateProfileIntA("Experimental", "NewServerNewWorld", 1, ini) != 0;
			// (r1033, 12-25, class AL; ServerMadeRules.h Reach) where a server-made character is given a body and where one missing is said are one
			// rule: its cell is loaded here, within 6,000 of our player. Default 1 (headless: server_made_rules_test); 0: two reaches, 6,000 and 12,288.
			g.spawnOneReach = GetPrivateProfileIntA("Experimental", "SpawnOneReach", 1, ini) != 0;
			// (r1033, 12-25) and with 1 in any cell loaded here, as in single player: the body is made in its own cell (CreateReferenceAtLocation).
			// Needs SpawnOneReach. Default 1 since build 468 (coordinator, 12-25): played on build 467, probe-r1033-far-encounter, 22:36 UTC:
			// the engine takes the cell it is given. A road encounter's three (FD000087..89 in cell 00009A06) were `made in the loaded cell ...
			// it stands there` in all three games, the host's 7,284 units off; no `NOT THERE`, no desync. Its control (0) left the host with
			// `beyond the 6000 a body is placed at: not shown yet`, and the same build's walk-short FAILED on just that: the server's road
			// encounter 7,128 off, a body in no game for 31 s (`enable FD000092 still wrong at the end`). 0: bodies only within 6,000.
			// (r1053, 12-26) It is also where an ADOPTED body (a quest's created character this game holds) is enabled: 467's stall-mq104-52-enter,
			// MQ104's soldiers FD000084 and FD000087, nobody in three games for 36 s (headless: server_made_rules_test). 0 brings that back too.
			g.spawnsByCell = GetPrivateProfileIntA("Experimental", "SpawnsByCell", 1, ini) != 0;
			// (r1079, 12-27; SpawnBook.h Lost) a server-made body whose cell unloads and loads again is still the server's: taken back when the engine
			// builds it again, placed again when it does not. Default 1 (headless: spawn_book_test); 0: nobody's, removed, and never placed again (471).
			g.spawnsCellReload = GetPrivateProfileIntA("Experimental", "SpawnsCellReload", 1, ini) != 0;
			// (r1079, 12-27; SpawnBook.h Refused) a server-made body the engine did not make when asked waits and is asked for again. Default 1
			// (headless: spawn_book_test); 0: tried once and dropped, nobody there for good (473a).
			g.spawnsMadeOrWait = GetPrivateProfileIntA("Experimental", "SpawnsMadeOrWait", 1, ini) != 0;
			// (r1079, 12-27; Spawns.cpp WorldOf) a server-made body is made in the worldspace of its own loaded cell, whatever our player's cell is.
			// Default 1 (headless: server_made_rules_test, the space rule); 0: our player's, none made while our player has no cell (473b).
			g.spawnsCellsWorld = GetPrivateProfileIntA("Experimental", "SpawnsCellsWorld", 1, ini) != 0;
			// (r1091, 12-27; SpawnBook.h Follow) the record a server-made body is made from is where the server has the character NOW, not where it was
			// first put: after its cell went, after a load, while it waits. Default 1 (headless: spawn_book_test); 0: the first place, so a body stood
			// where nobody is once the character had walked on (473, region-ext-mq104-irileth-walk, FD000077).
			g.spawnsAtPresent = GetPrivateProfileIntA("Experimental", "SpawnsAtPresent", 1, ini) != 0;
			// (r1100, 12-28; SpawnBook.h Earlier) every body the engine let go with its cell stays known until it is built again, not only a character's last one:
			// each is put away then. Needs SpawnsCellReload. Default 1 (headless: spawn_book_test); not yet run in a game. 0: a character let go twice
			// leaves its first body standing as nobody's when that cell loads again.
			g.spawnsLostAll = GetPrivateProfileIntA("Experimental", "SpawnsLostAll", 1, ini) != 0;
			// (r1098, 12-27; CorpseRules.h, Corpses.cpp) a dead placed character lies where the server says: a body is made of one this game does not have in
			// memory, and its own reference is put there when it comes. Default 1 (headless: corpse_rules_test); not yet run in a game. 0: nobody there, or
			// dead at its home (stall-mq105-10-travel, d474c: 000DC8DE, 0008222E).
			g.corpsePlace = GetPrivateProfileIntA("Experimental", "CorpsePlace", 1, ini) != 0;
			// (coordinator, 12-28; CorpseRules.h Decide) a dead body that is on the screen is moved to the server's place too. Default 0 since proof build
			// d474m's game run: the move did not hold against each engine's own ragdoll physics and threw one body 8,800 units; 1: as r1098 wrote it.
			g.corpseMoveShown = GetPrivateProfileIntA("Experimental", "CorpseMoveShown", 0, ini) != 0;
			// (r1177, 12-30; CorpseRules.h StepHold, Corpses.cpp) a dead body on the screen rests within CorpseHoldUnits of the server's place (`npc lies`), its
			// ragdoll moved whole; one on no screen goes there before its place is loaded. CorpseHoldDrop: units under the place that count as fallen off;
			// CorpseHoldTries: moves before it is left and said (`corpses: FAIL`). Default 1 (headless: corpse_rules_test); not yet run in a game. 0: each
			// game's own ragdoll decides (30 of 67 bodies over 2 m apart between screens, g12p, 30 Dec); the rest lines are still said.
			g.corpseHold = GetPrivateProfileIntA("Experimental", "CorpseHold", 1, ini) != 0;
			// (r1177, 12-30) units from the place
			g.corpseHoldBound = static_cast<float>((std::min)(1000, (std::max)(10, static_cast<int>(GetPrivateProfileIntA("Experimental", "CorpseHoldUnits", 50, ini)))));
			// (r1177, 12-30) units under it
			g.corpseHoldDrop = static_cast<float>((std::min)(5000, (std::max)(30, static_cast<int>(GetPrivateProfileIntA("Experimental", "CorpseHoldDrop", 110, ini)))));
			// (r1177, 12-30) moves before it is left
			g.corpseHoldTries = (std::min)(100, (std::max)(0, static_cast<int>(GetPrivateProfileIntA("Experimental", "CorpseHoldTries", 5, ini))));
			// (r1100, 12-28; CorpseRules.h, Corpses.cpp) a living placed character of the server's that this game does not have in memory, where its place is
			// loaded here, gets a body too, driven by the stream until its own reference is shown. Default 1 (headless: corpse_rules_test, living_wire.py); not
			// yet run in a game. 0: that player fights nobody they can see (r1048's evidence, 25 Dec: the deer 000DC552).
			g.livingPlace = GetPrivateProfileIntA("Experimental", "LivingPlace", 1, ini) != 0;
			// (r1055, 12-26; PuppetRules.h PlaceRule) a server move of more than 1,024 units is written where the target's cell is attached in this game,
			// not where it is within 6,144 of our player: MQ104 55's soldiers, 6,171 to 6,464 off in a loaded cell, stayed at their old place; and
			// one inside 6,144 whose cell is not attached (the grid's centre lags our player) is held. Needs PuppetSafeWarp. Default 1 (headless:
			// puppet_rules_test); not yet run in a game. 0: the distance alone.
			g.placeByCell = GetPrivateProfileIntA("Experimental", "PlaceByCell", 1, ini) != 0;
			// (r1150, 12-30; PuppetRules.h CellChange) a copy that walks over an outdoor grid line (every 4,096 units) with its 3D and controller up is written
			// on: before, it stood 2 s and jumped ~450 units on every screen (batch-1230-0054, guard 0003704B). A door, another worldspace, a first sighting
			// or fresh 3D holds as before. Default 1 (headless: puppet_rules_test); not yet run in a game. 0: every cell change holds 2 s.
			g.gridLineNoHold = GetPrivateProfileIntA("Experimental", "GridLineNoHold", 1, ini) != 0;
			// (r1069, 12-27; MoveRules.h, SafeMove.h) every engine MoveTo of ours, and a story move word, waits until the engine has initialised the
			// reference: build 469, stall-mq105-10-travel, Fetch moved a guard whose cell was still being read, its race null (SkyrimVR.exe+05F70E3).
			// Held and asked again, never dropped. Default 1 (headless: move_rules_test, with the off case); not yet run in a game. 0: moved at once.
			g.safeActorMove = GetPrivateProfileIntA("Experimental", "SafeActorMove", 1, ini) != 0;
			// (r1023, 12-25, class AB step C; CastDigestRules.h) the desync digest looked every subject up as a form, so a character a quest of the server's
			// created (FD) was never compared. With 1 it is its body here, and having none is said (`x`). Default 1 (headless: cast_digest_rules_test); 0.
			g.castInDigest = GetPrivateProfileIntA("Experimental", "CastInDigest", 1, ini) != 0;
			// (r1056, 12-26) the same for the server's own spawns (NetIds, FE: MQ105's phantoms, a fight's foes, a conjured creature), whose deaths this
			// game shows and answered `-` for. The server's half is SK_SPAWNS_IN_DIGEST. Default 1 (headless: cast_digest_rules_test, desync.rs r1056_
			// tests; not yet played); 0: looked up as a form, never compared.
			g.spawnsInDigest = GetPrivateProfileIntA("Experimental", "SpawnsInDigest", 1, ini) != 0;
			// (r1050, 12-26; sk/net/StatePipe.h ShownTimes) an answer to the server's digest ask says since when this game has shown what it shows, on
			// the server's clock, and a value that changed since the last digest is digested at once: the server measures how long a thing was wrong,
			// not how long until it asked again. Default 1 (headless: statepipe_test, desync.rs r1050_ tests; not yet played); 0: no stamps.
			g.digestStamps = GetPrivateProfileIntA("Experimental", "DigestStamps", 1, ini) != 0;
			// (r1018, 12-24, class AD; ServerMadeRules.h ViaSpawns) the ledger's right hand (`equip`) of a character the server made (FE, FD) looked its id
			// up as a form, which no game has: kept for ever, never shown. With 1 its body is the spawns' one. Default 1 (headless: server_made_rules_test); 0.
			g.equipServerMade = GetPrivateProfileIntA("Experimental", "EquipServerMade", 1, ini) != 0;
			// (r1018, 12-24, class AD) the same for the region sim's combat words (Sim.cpp) and its ragdoll stream (BrawlBodies.cpp): it runs the
			// characters a quest created (FD) too. Default 1 (headless: server_made_rules_test); 0: looked up as a form, never found.
			g.regionServerMade = GetPrivateProfileIntA("Experimental", "RegionServerMade", 1, ini) != 0;
			// (r1018, 12-24, class AD; PuppetSeat.h LedgerSeat) a seat the server told before its list named the NPC was dropped (half of Helgen's).
			// With 1 it is taken from this game's mirror of the ledger once the NPC is named. Default 1 (headless: puppet_seat_test, word_parity); 0: dropped.
			g.furnHeldUntilNamed = GetPrivateProfileIntA("Experimental", "FurnHeldUntilNamed", 1, ini) != 0;
			// (r1020, 12-24, class AD part 3(c); Unresolved.h) a word of the server's this game cannot apply was dropped or kept for ever with no line
			// (docs/re/WIRE.md: 28 of 46 words). With 1 each says so once, in one shape the gym counts (`unresolved: <word> names <ID>: ..`). Lines only:
			// nothing else changes. Default 1 (headless: unresolved_rules_test, test_unresolved_funnel); 0: no lines.
			g.unresolvedLoud = GetPrivateProfileIntA("Experimental", "UnresolvedLoud", 1, ini) != 0;
			// (r1020, 12-24, class AD; UnresolvedRules.h KeepsShare) the server's health of a foe (`fight hp`) that has no body here was forgotten: its
			// body came at full health and stood so until the next blow. With 1 it is shown when the body is here. Default 1 (headless:
			// unresolved_rules_test); 0: forgotten, as before.
			g.fightHpHeld = GetPrivateProfileIntA("Experimental", "FightHpHeld", 1, ini) != 0;
			// (r916, 12-21; docs/re/AI.md 29) the one thing the update not run under PuppetNoProcess did for a commanded idle: the retry of a
			// forced idle stop the graph refused (middleHigh+0x330 -> AIProcess::StopCurrentIdle(actor, true), +0x6548C0). With 1 the guard
			// makes that same call for an NPC it does not let the engine process, so an idle asked to stop does stop (PuppetRules.h
			// RetriesIdleStop). Only inside PuppetNoProcess's hook: nothing is installed for it. Default 1; 0: no retry, as r913 left it.
			g.puppetIdleStopRetry = GetPrivateProfileIntA("Experimental", "PuppetIdleStopRetry", 1, ini) != 0;
			// (r916, 12-21) the engine's queued conversation with the player (high+0x464, queued by SetDialogueWithPlayer on an actor with no
			// 3D; the update started it by this game's player's distance) is dropped for such an NPC: its talks open on the server's word
			// (Talk.cpp), and a queue left set would fire the day it is handed back (PuppetRules.h DropsQueuedTalk). Only inside
			// PuppetNoProcess's hook. Default 1; 0: the queue is left as it is, as r913 left it.
			g.puppetQueuedTalkDropped = GetPrivateProfileIntA("Experimental", "PuppetQueuedTalkDropped", 1, ini) != 0;
			// (r921, 12-21; docs/re/AI.md 30; docs/design/visible-effects.md "Look") where a restrained server NPC looks and whether its body
			// turns to it are the server's word (ShieldKin.Show kind 7): Npcs.cpp InstallLookGuards makes three calls inside
			// Actor::ProcessTracking not happen for it (the engine's pick of a default target +0x616347, its path look-ahead point +0x6165AD,
			// the body's turn to the look point +0x616646) and puts the server's target in the engine's own slot with the engine's own setter
			// (PuppetRules.h LookSlot, LookSlotOp). VR 1.4.15 only. Default 1; 0: no hook is installed and the word is not applied: each
			// game's engine looks where it chooses from its own view, as before r921.
			g.puppetLookServer = GetPrivateProfileIntA("Experimental", "PuppetLookServer", 1, ini) != 0;
			// ([Experimental] AwayStill is gone: productionized by r760. Mq-run round 220: a server NPC's loaded copy that the server has in
			// another space and AwayAtServer does not move now is silenced where it stands, once per 3D load (PuppetRules.h AwayStill,
			// Npcs.cpp). Default 1 since round 220, 12-02, in every gym run since; its off path, left to this game's engine, is gone.)

			// (mq-run round 303) a puppet dragon the server flies (`shieldkin.npc fly`, server flystate.rs): its graph driven by the server's
			// flight state (take-off, cruise, hover, land: PuppetRules.h FlyStep), its own take-off held off on the ground (allowFlying),
			// and its pose written at any distance while it is 3D-loaded here (PlaceRule's flyer reach, not kLoadedReach). Default 0 until
			// run in game (headless: puppet_rules_test); 0: the server's line is kept but nothing is done with it, as before.
			g.flyState = GetPrivateProfileIntA("Experimental", "FlyState", 0, ini) != 0;
			// (r969, 12-23) default on, read only with FlyState; `0`: r934's remembered steps (FlyStep), whose early LandEnd left the engine
			// landing for the whole ground phase.
			g.flyGraphOwn = GetPrivateProfileIntA("Experimental", "FlyGraphOwn", 1, ini) != 0;
			// (mq-run round 307) a scene of a quest the server runs is the server's (`shieldkin.scene playing`, server scenestream.rs): this
			// game's engine copy of one the server does not play is stopped (Scene.Stop, after kSceneGrace), and every scene fragment (SF_) of
			// a server quest's scene is dropped here (the world host's too), so a save's playing scene or the game's own start never moves an
			// actor or sets a stage; a scene the server plays still plays here for its lines (PuppetRules.h GameSceneStep, DropSceneFragment).
			// Nothing is done before the server's first line (an older server). (r479) A scene the server lists at phase -1 (waiting to begin there)
			// is not yet the server's: this game's copy is stopped after the grace too. Default 1 since r479 (the owner's 12-07 decision: nothing
			// shared is run by a player's game; leg 07 of batch-1208-0522: with it off the host ran 16 main-quest scene fragments, MQ201's carriage
			// scene's among them, and rode off alone; no in-game failure was ever tied to it; headless: puppet_rules_test). 0: the off-switch.
			g.serverScenes = GetPrivateProfileIntA("Experimental", "ServerScenes", 1, ini) != 0;
			// 12-14, batch-1214-1819/47ff6061. Keep server-owned enable facts through the local script echo window.
			g.serverEnableHold = GetPrivateProfileIntA("Experimental", "ServerEnableHold", 0, ini) != 0;
			// (r902) the cellar racks: each game's own WeaponRack script disabled 000A0D67 24 s after the server's enable was told, past the 4 s echo
			// window; put back only after the 1 Hz poll and the server's refusal (1.61 s wrong, probe-r880-rack-enable-hold). 0: kApplyEcho only.
			g.serverEnableHoldKeep = GetPrivateProfileIntA("Experimental", "ServerEnableHoldKeep", 1, ini) != 0;
			// (r1002, 12-24, runs r997f-r969 and r997n-r969-h) a character the server has disabled, enabled by this engine, is put off again within
			// kPutBackGrace for as long as the server's value stands (EnableHoldRules.h). 0: put on once, then watched by nothing.
			g.actorDisableHold = GetPrivateProfileIntA("Experimental", "ActorDisableHold", 1, ini) != 0;
			// (r1002, 12-24, r998's finding) a claim repeated after its answer gets the verdict alone (server r918): the mirror's own ledger value is
			// put back then for furn, equip, hostile and target as well (sk/net/StatePipe.h Mirror::denyPutsBack). 0: the claim stayed.
			g.denyPutsBack = GetPrivateProfileIntA("Experimental", "DenyPutsBack", 1, ini) != 0;
			// ([Experimental] HostPuppet is gone: productionized by r760. Mq-run round 331: the world host's game is a puppet for quest stage
			// fragments too: a QF_ fragment of a quest the server has is dropped there as in a guest's game, and the server sends the host the
			// stage's commands (server SK_HOST_PUPPET, on by default, said in its caps as `host_puppet`; without that word nothing changes:
			// PuppetRules.h DropQuestFragment). The engine's own start of a quest the server has not yet (MQ101 0) still runs in the host.
			// Every counted gym run since 12-09 set it (361 launches, 284 scene passes, none without it); its off path, the host running the
			// server's quests' stage fragments itself and answering `qf 0`, is gone.)

			// (mq-run round 307) the pilot's people list (Eyes.cpp People, Senses.cpp) takes a dragon the server flies (`shieldkin.npc fly`)
			// at any distance while it is 3D-loaded here, not only within 4000 (round 304: Alduin's orbit, 4038-4500 off, was never listed).
			// Default 1 (headless: puppet_rules_test ListActor); 0: 4000 for every actor, as before.
			g.flyerSight = GetPrivateProfileIntA("Experimental", "FlyerSight", 1, ini) != 0;
			// (mq-run round 316) an NPC walking to greet a player (`shieldkin.story coming`, server coming.rs) is kept per NPC (ComingRules.h)
			// and written into the pilot's eyes as "coming" (tools/linux/wait_coming.py reads it). It only adds data to the eyes: default 1;
			// 0: the line is ignored and "coming" is always [].
			g.comingFact = GetPrivateProfileIntA("Experimental", "ComingFact", 1, ini) != 0;
			// (mq-run round 372, sc-act2-script-away: gate 000F823B in Bjorn's game) a two-state activator counts as loaded here only with its 3D
			// AND its parent cell attached (a buffered interior keeps the 3D of a detached cell: its script's SetOpen ran there and played nothing;
			// the world report carried it as loaded with a stale pose); when it arrives (cell attached, 3D there) the server's fact is put on once:
			// SetOpen when its script differs, its script's own SetDefaultState when the script agrees and the 3D was kept through the absence;
			// and a queued SetOpen whose value is not the latest fact's is not run (OpenOnAttachRules.h; Quests.cpp, Story.cpp). No headset
			// assumption. Default 0 until sc-act2-script-away passes in game.
			g.openOnAttach = GetPrivateProfileIntA("Experimental", "OpenOnAttach", 0, ini) != 0;
			// (mq-run round 392) MQ101's ride with three players: each game pinned its player to where its own cart reference read back, and
			// in four runs' logs that was the road's start for the two joiners while the cart was placed 13,000 units on. On: the seated
			// player's place is the server's horse pose + the hitch + the seat (RideSeatRules.h; Quests.cpp HoldSeat), the cart is placed
			// from the server's pose whether or not the horse's 3D is here, and a cart that is not loaded is brought to its rider
			// (Npcs.cpp). With the server's seat facts (rideseats.rs: class 20 `ride`, `shieldkin.ride seats`) the first party slot is held
			// the same way at its own row (the engine's SetVehicle link and idle stay; without the facts it keeps the engine's seat), and
			// the other players' bodies are placed at their rows (Avatars.cpp RideBody). No headset assumption. Default 0 until the probe
			// mqrun-00r-mq101-ride shows no `ride-seat: ... FAR` line in any game.
			g.rideSeatFromServer = GetPrivateProfileIntA("Experimental", "RideSeatFromServer", 1, ini) != 0;  // (round 392; on since batch 455 with SK_RIDE_OWNS_BODIES: leg 00 at 453 left the party behind, batch-1218-2228)
			// (r860, docs/design/mq101-own-carts.md section 3; RideSeatRules.h) MQ101's opening with a cart of one's own (server owncarts.rs).
			// CartKeyframed: a cart `shieldkin.ride hitch` names is keyframed once its 3D is loaded (again after a reload), its pitch and
			// roll 0, its place and heading the server's; its own motion type is put back when the ride ends (453's tipped cart: a live
			// Havok body teleported every frame). RideOwnHide: while `shieldkin.ride own` is 1 the other players' bodies are culled (shown
			// again at the fold). RideOwnBring: while it is 1, a ride's cart or rider not loaded here is brought to the player within
			// 6144 units (2048 before), riders too. RideOwnFirstSeat: a server seat more than 4096 units off is reached under a fade to
			// black and back. Each default 1 (the owner's rule for character work); no headset assumption (the fade is the engine's).
			g.cartKeyframed = GetPrivateProfileIntA("Experimental", "CartKeyframed", 1, ini) != 0;
			g.rideOwnHide = GetPrivateProfileIntA("Experimental", "RideOwnHide", 1, ini) != 0;   // (r860, 12-19)
			g.rideOwnBring = GetPrivateProfileIntA("Experimental", "RideOwnBring", 1, ini) != 0;   // (r860, 12-19)
			g.rideOwnFirstSeat = GetPrivateProfileIntA("Experimental", "RideOwnFirstSeat", 1, ini) != 0;   // (r860, 12-19)
			// (r1121, 12-29) RideSeatJumpOnce default 1: that far seat is measured from where we hold the player, once held (RideSeatRules.h
			// JumpFrom); 0: from the place the engine reads, the ride's start all ride long, so the screen went black every 30 s.
			g.rideSeatJumpOnce = GetPrivateProfileIntA("Experimental", "RideSeatJumpOnce", 1, ini) != 0;   // (r1121, 12-29)
			// (mq-run round 347) the two Throat of the World gales (trigger 00105965 / wall 00106384, trigger 0010F764 / wall 0010F765) are
			// written into the pilot's eyes as "gales": up while the trigger is enabled (tools/linux/gale_shout.py reads it instead of
			// inferring a cleared wall from its own cast). It only adds data to the eyes: default 1; 0: "gales" is always [].
			g.galeEyes = GetPrivateProfileIntA("Experimental", "GaleEyes", 1, ini) != 0;
			// (mq-run round 229, batch-1202-1135 Freya) our living player left in one nonzero knock state for 25 s (KnockHoldRules.h
			// PlayerStep; hers sat in 5, the get-up's start, for 42 minutes and never moved) is logged every 10 s and the engine's knock
			// cycle asked again (a token PushActorAway on herself), at most 3 times. Default 1 (headless: knock_hold_test); 0: log only.
			g.playerGetUp = GetPrivateProfileIntA("Experimental", "PlayerGetUp", 1, ini) != 0;
			// (mq-run round 270; 12-25: default 1. Proven in game on build 463, batch-1225-0510, hosted and hostless: probe-r938-head-facts, which is
			// head-execution-same at the leg's switches, met every check of its own: the server's kill move took the head off, the fact was ledgered,
			// each game applied it, Freya's again after her relaunch. With 0 each game's own block scene decapitated: a game doing the server's work.)
			g.headFacts = GetPrivateProfileIntA("Experimental", "HeadFacts", 1, ini) != 0;
			g.partyMarks = GetPrivateProfileIntA("Experimental", "PartyMarks", 1, ini) != 0;            // (mq-run round 276; r874, 12-20: ON with the server's SK_PARTY_MARKS)
			g.newRunForgets = GetPrivateProfileIntA("Experimental", "NewRunForgets", 1, ini) != 0;      // (r1097, 12-28)
			g.marksNewRun = GetPrivateProfileIntA("Experimental", "MarksNewRun", 1, ini) != 0;          // (r1093, 12-27)
			g.tripsFromParty = GetPrivateProfileIntA("Experimental", "TripsFromParty", 1, ini) != 0;    // (r1093, 12-27)
			g.act2Settle = GetPrivateProfileIntA("Experimental", "Act2Settle", 1, ini) != 0;            // (mq-run round 286, a correction: on)
			g.scanRebaseline = GetPrivateProfileIntA("Experimental", "ScanRebaseline", 1, ini) != 0;    // (mq-run round 286, a correction: on)
			// (ActivatorFacts: on since build 417. Proven in game on build 413, batch-1211-1137/bd30cd47, karthspire-chain-shared PASS with 3 games:
			// the host's pull told once, the server's one `use` fact, Bjorn's and Freya's games ran the chain as their own player 20 ms later, and
			// Bjorn on a fire tile took no damage in his own game. Leg 09 (build 413) needs it: without it only the puller's fire goes out.)
			g.activatorFacts = GetPrivateProfileIntA("Experimental", "ActivatorFacts", 1, ini) != 0;    // (mq-run round 286)
			g.equipHands = GetPrivateProfileIntA("Experimental", "EquipHands", 0, ini) != 0;            // (mq-run round 270)
			// (mq-run round 270) (r880, 12-20: default ON, =0 off; r877's census) the census carries each quest item's count, so the server
			// (questitems.rs SK_QITEM_COUNTS, on) sees a duplicate and takes it back; off sent 0 and no one saw it. Proof at ship + this key
			// alone: qitem-count-dup PASS batch-1219-1208/98047307, batch-1216-2012, batch-1215-1150. The sim game always sent real counts
			// (simgame/loot.rs inv_report): ship now matches it
			g.questItemCounts = GetPrivateProfileIntA("Experimental", "QuestItemCounts", 1, ini) != 0;
			// (mq-run round 81, leg 9's Cultists) a quest this game's own engine starts that creates actors (a Ref alias filled by "create
			// reference" of an actor base: Dragonborn's DLC2CultistAmbush) while the server runs the story, the server not its starter, is
			// stopped as a world encounter is (EncounterRules.h StopsOwnSpawnStart). Default 1; 0 is the off-switch.
			g.ownSpawnQuestsStop = GetPrivateProfileIntA("Experimental", "OwnSpawnQuestsStop", 1, ini) != 0;
			// (r1088, 12-27) build 472 stopped its own copy of the Cultists' quest the server had started: 255 on three screens, 0 on the server
			g.serverStartKept = GetPrivateProfileIntA("Experimental", "ServerStartKept", 1, ini) != 0;
			// (r1088, 12-27) build 472: Delphine's goodbye 000328EE, chosen by the party, was said by no engine
			g.goodbyeSaid = GetPrivateProfileIntA("Experimental", "GoodbyeSaid", 1, ini) != 0;
			// (r1092, 12-27) build dev474a: the talk after Delphine's goodbye opened as an empty menu and stayed so
			g.talkOverLastLine = GetPrivateProfileIntA("Experimental", "TalkOverLastLine", 1, ini) != 0;
			// (round 81) a server puppet's blow lands on a run-time local actor the server does not know that is hostile to our player
			// (EncounterRules.h UnknownFoeTakesBlow): such an actor is never both unhurtable and hostile. Default 1; 0: visual only as before.
			g.unknownFoeHarm = GetPrivateProfileIntA("Experimental", "UnknownFoeHarm", 1, ini) != 0;
			// (mq-run round 90) a hostile run-time actor of this game's own that the server does not know is told to the server, which adopts it
			// or tells this game to remove it, and until then its hits harm nobody (EncounterRules.h IsUnknownFoe, Harm.cpp). Default 1; 0: as before.
			g.unknownFoeReport = GetPrivateProfileIntA("Experimental", "UnknownFoeReport", 1, ini) != 0;
			// (mq-run round 130) a placed leveled actor is the server's pick on this screen (the state pipe's `lvl` fact, server-rs leveledpick.rs):
			// rebased to the NPC_ the server rolled before its 3D, else taken down, rebased and shown once (LeveledPick.cpp, LeveledPickRules.h).
			// Default 1; 0: this engine's own roll, as before (one screen's Fox, another's Rabbit).
			g.leveledPick = GetPrivateProfileIntA("Experimental", "LeveledPick", 1, ini) != 0;
			// (mq-run round 275) never rebase to a pick that takes its traits from a template or has no combat style: left as this engine
			// rolled it (SkyrimVR.exe+0842FF0, the combat behaviour tree on a null combat style; docs/re/crash-0842ff0.md)
			g.leveledPickSafeBase = GetPrivateProfileIntA("Experimental", "LeveledPickSafeBase", 1, ini) != 0;
			// (mq-run round 277, docs/re/LEVELED.md) the engine's own leveled build makes a reference the server's pick: its leveled reset
			// (+05DDD70) re-rolls it with no 3D and its roll (the call at +019BEFF, hooked) answers the pick, so a templated pick is built as
			// the engine's own roll would (the safe-base gap closed). VR only (flat: the bare path). Default 0 until leveled-templated-fight passes.
			g.leveledPickEngineBuild = GetPrivateProfileIntA("Experimental", "LeveledPickEngineBuild", 0, ini) != 0;
			// (r473, docs/re/crash-leveled-rebase.md: four engine-thread crashes 12-07/08, each on or right after an actor swapped by LeveledPick)
			// LeveledPickSettle: a disable, rebase, engine build or enable of ours waits until the Loading Menu has been closed 1.5 s and 45
			// frames and the reference's cell is attached, a rebase after our disable until it has been down 0.75 s, one such step per pass
			// (LeveledPickRules.h SettledFor). On since build 417: leg 03 (Bleak Falls Temple) ran crash-free with it twice on build 413
			// (batch-1211-1033/bd30cd47: 20 min, 16 rebases; bd30cd47-1: 41 min, 20 rebases), where the run before crashed at SkyrimVR.exe+0C9EBF9
			// 65 ms after the load closed (batch-1211-0851/bd30cd47-1). 0: as before.
			g.leveledPickSettle = GetPrivateProfileIntA("Experimental", "LeveledPickSettle", 1, ini) != 0;
			// (r974, 12-23, RECOUNT N11; default 0: disabling and enabling a fighting puppet is unproven in the engine) LeveledPickInFight=1: a leveled
			// actor in the SERVER's fight is swapped to the server's pick by the engine's own build (needs LeveledPickEngineBuild=1). 0: kept as rolled
			g.leveledPickInFight = GetPrivateProfileIntA("Experimental", "LeveledPickInFight", 0, ini) != 0;
			// LeveledPickBare: 0 never swaps a reference's base bare (RemoveByType ExtraLeveledCreature + SetObjectReference); only the engine's
			// own build (LeveledPickEngineBuild) makes the pick, else this engine's roll stays. The experiment's switch. Default 1 (as before).
			g.leveledPickBare = GetPrivateProfileIntA("Experimental", "LeveledPickBare", 1, ini) != 0;
			// (r1006, 12-24, class S: 000EC18A a Skeever on two screens, the server's Wolf on the third; LeveledPickRules.h has each one's evidence)
			// LeveledPickAway: the swap in a cell not attached yet; LeveledPickHoldsDown: nobody else shows it mid-swap; LeveledPickBuildDown: the
			// engine's build in an attached cell by our own down and show-again; LeveledPickRecheck: every pick again after a load. 0: as before.
			g.leveledPickAway = GetPrivateProfileIntA("Experimental", "LeveledPickAway", 1, ini) != 0;
			// (r1126, 12-29) LeveledPickGridCalm default 1: a drawn creature of the wrong kind is taken down only once its cell has been attached and the
			// player in one cell for a second, never inside the grid move that attaches it (LeveledPickRules.h kGridSeconds; the host's crash at
			// SkyrimVR.exe+0714EB2 on rabbit 00105A3F); 0: in the pass that first sees the cell attached.
			g.leveledPickGridCalm = GetPrivateProfileIntA("Experimental", "LeveledPickGridCalm", 1, ini) != 0;
			// (r1126, 12-29) LeveledPickSeesLoad default 1: a load door's loading screen restarts LeveledPickSettle's wait by the menu's close event; the
			// per-frame check never saw one, so swaps ran 75 ms after it closed (LeveledPickRules.h LoadWatch). 0: only a screen a frame saw.
			g.leveledPickSeesLoad = GetPrivateProfileIntA("Experimental", "LeveledPickSeesLoad", 1, ini) != 0;
			// (r1126, 12-29) HoldEndsAdoption default 1: the copy a hold of the server's puts away stops being that character's body in the same moment
			// (ServerMadeRules.h PutAwayEndsAdoption). 0: at the next look at the aliases, up to 0.25 s later.
			g.holdEndsAdoption = GetPrivateProfileIntA("Experimental", "HoldEndsAdoption", 1, ini) != 0;
			// (r1126, 12-29) SeatEndsRide default 1: a server NPC still on its cart (Actor +0x1E8) is taken off it before it enters the server's seat; the
			// engine refuses the seat otherwise (PuppetSeat.h; Ulfric and three prisoners in Helgen). 0: refused.
			g.seatEndsRide = GetPrivateProfileIntA("Experimental", "SeatEndsRide", 1, ini) != 0;
			// (r1126, 12-29) SeatInstantIdle default 1: the two instant furniture idles whose event no animation set names take the event of the ordinary
			// enter idle beside them (PuppetSeat.h; Helgen's headsman and Hadvar's ledger). 0: the engine refuses those seats.
			g.seatInstantIdle = GetPrivateProfileIntA("Experimental", "SeatInstantIdle", 1, ini) != 0;
			// (r1126, 12-29) SeatQuickIdle default 1: the five furniture whose one enter idle is kept from the quick entry a puppet makes take it all the
			// same (PuppetSeat.h; Eorlund at the Skyforge). 0: the engine refuses those seats.
			g.seatQuickIdle = GetPrivateProfileIntA("Experimental", "SeatQuickIdle", 1, ini) != 0;
			g.leveledPickHoldsDown = GetPrivateProfileIntA("Experimental", "LeveledPickHoldsDown", 1, ini) != 0;  // (r1006, 12-24)
			g.leveledPickBuildDown = GetPrivateProfileIntA("Experimental", "LeveledPickBuildDown", 1, ini) != 0;  // (r1006, 12-24)
			g.leveledPickRecheck = GetPrivateProfileIntA("Experimental", "LeveledPickRecheck", 1, ini) != 0;  // (r1006, 12-24)
			// (mq-run round 275) a map trip to a carriage city only when the carriage's drop is kViaWalk or more from the player (Travel.cpp)
			g.viaFarOnly = GetPrivateProfileIntA("Experimental", "ViaFarOnly", 1, ini) != 0;
			// (mq-run round 104) our blow is told to the server (HitSync), and a mate's applied here, by the party's word (statepipe::PartyFoe:
			// a foe the server fights the party with first, whatever its crime faction; net Coop.h HitSyncFoe). Default 1; 0: the old rule
			// (no crime faction), which left mqrun-05-mq105's Hunter 0010190C unkillable on every screen.
			g.hitPartyWord = GetPrivateProfileIntA("Experimental", "HitPartyWord", 1, ini) != 0;
			g.crimeBlowTold = GetPrivateProfileIntA("Experimental", "CrimeBlowTold", 1, ini) != 0;  // (round 371: a neutral blow on a server-streamed puppet is told, for the crime judge)
			// (mq-run round 103, combat-continuity-ends) a death this game remembers (DeadStayDead's watch, a held death) is the server's
			// ledger's: a new run of the server, an `alive` word or a ledger value 0 drops it, and the watch kills again only while the live
			// ledger has the actor dead (PuppetRules.h RememberedDeath; DeathRelay.cpp). Default 1; 0: the watch outlives the run as before.
			g.deathLedgerOwns = GetPrivateProfileIntA("Experimental", "DeathLedgerOwns", 1, ini) != 0;
			// (round 81, leg 0's MQ101DragonAttack in Bjorn's game) a quest the server runs that will not start here because aliases of its
			// can't fill in this game (a forced reference the server's own fragments disabled, a unique actor with no reference here) is
			// started with those aliases optional, this game only, and their flags put back once it runs (QuestStartRules.h). Default 1.
			g.questStartRelax = GetPrivateProfileIntA("Experimental", "QuestStartRelax", 1, ini) != 0;
			// (mq-run round 74, leg 6's MQ106 72 by the host's report) this game's own dialogue with a person the server runs the dialogue of
			// (no conversation of ours, read along or forced on the server) is never the engine's: a click in it is held (TalkWire.h
			// Click::HoldOwn) and such a menu is closed as it opens (EngineOwnMenu), so no info's fragment runs here alone. The server's
			// conversation decides. Default 1 (headless: talk_pick_test); 0 is the emergency off-switch.
			g.ownDialogueHold = GetPrivateProfileIntA("Experimental", "OwnDialogueHold", 1, ini) != 0;
			// (mq-run round 82, stall-mq106-72-mound) a restraint the story put on an actor (its Actor.SetRestrained true: FXDragonMoundScript
			// on Sahloknir) is the story's: releasing a replica to this game's AI (replica::Unsilence, a seat's or a fight's moment unrestrained)
			// never says `SetRestrained 0` over it; the story's own SetRestrained false ends it. Default 1; 0 is the emergency off-switch.
			g.storyRestraint = GetPrivateProfileIntA("Experimental", "StoryRestraint", 1, ini) != 0;
			// (mq-run round 125, leg 6) the sim's swing target is picked among every actor in the hand's reach, not only the server-driven
			// ones: when the nearest is this game's own (a Cultist the server does not know), no Attack goes to the sim (the engine's own
			// hit is that blow's, relayed by HitSync). Before, Freya's blows at a Cultist landed on Delphine, the nearest server-driven
			// actor, in the server's sim. Default 1; 0 is the emergency off-switch.
			g.swingSeesAll = GetPrivateProfileIntA("Experimental", "SwingSeesAll", 1, ini) != 0;
			// (mq-run round 127) the talk gate (Talk.cpp ActivateThunk) asks the party's word (statepipe::PartyFoe: the server's fight first,
			// then a cause every game shares) instead of this engine's own IsHostileToActor: one game's hostility (a copy's crime anger, an
			// angry flag only this save has) no longer keeps our player from the server's conversation, and the server refuses a talk with an
			// NPC it fights us with (`refused hostile`, talk.rs foe_of_asker). Default 1; 0 is the emergency off-switch. Not proven in game.
			g.talkPartyWord = GetPrivateProfileIntA("Experimental", "TalkPartyWord", 1, ini) != 0;
			// (mq-run round 127, leg 7) the fight file lists only foes in our player's space with their 3D loaded (Fight.cpp Write): just after
			// a trip the place left behind's actors are still in the high-process list at their old coordinates, and the pilot fought a Flame
			// Atronach "638 away" in Riverwood. Default 1; 0 is the emergency off-switch. Not proven in game.
			g.foesHereOnly = GetPrivateProfileIntA("Experimental", "FoesHereOnly", 1, ini) != 0;
			// (mq-run round 131, MQ303 220) a quest item the story made at run time (a Create Reference to Object alias: MQ303's staff) has its
			// own FF id in each game, so its pickup is asked for by its quest and alias (`qa:<quest>:<alias>`, class quest); the losers take
			// their own copy away (Arbitration.cpp AliasItem). The server runs its own copy's take once (server-rs story.rs
			// created_item_taken). Default 1; 0 is the emergency off-switch (the take passes through, un-arbitrated, as before).
			g.createdAliasTakes = GetPrivateProfileIntA("Experimental", "CreatedAliasTakes", 1, ini) != 0;
			// (mq-run round 145) a party trip's `go` names each member's landing spot (`land=`, the server's landspot.rs: walkable ground the
			// server checked, the party spread): our player is set down at ours, not on the map marker (High Hrothgar's stands in a rock
			// hollow 770 from the navmesh, leg 13: three bots wedged there 8-17 minutes). Off: the marker and the slot offset, as before
			g.partyLand = GetPrivateProfileIntA("Experimental", "PartyLand", 1, ini) != 0;
			// (mq-run round 149, MQ303 30) a person the story made at run time (MQ303's gatekeeper, alias 2) has its own FF id in each game:
			// a Talk with it is asked of the server by the quest aliases that hold it (`alias=`), and a `talking ... @<quest>.<alias>` is shown
			// on this game's own copy (Talk.cpp AliasesOf / AliasActor). VR and flat alike (no hand or headset call). Default 1; 0 is the
			// emergency off-switch (the use goes to this game's own engine, as before; its line's stage is refused by the server).
			g.talkRuntimeAlias = GetPrivateProfileIntA("Experimental", "TalkRuntimeAlias", 1, ini) != 0;
			// (mq-run round 225, leg 07) at our granted Activate the speaker's own branch (Actor::exclusiveBranch) is set to what the
			// server's conversation opens on (TalkWire.h OwnBranchStart): a stale exclusive branch (Delphine's MQ106 00083058) made the
			// engine ask only that topic and open no menu. VR and flat alike. Default 1; 0: the engine's own branch is left as it is.
			g.talkOwnBranch = GetPrivateProfileIntA("Experimental", "TalkOwnBranch", 1, ini) != 0;
			// (mq-run round 301, batch-1203-1207 MQ302 120) a conversation the server started (a forced greet) opens only once this game
			// has applied the server's stage of its topic's quest (the greeting's conditions read it; the stage mirror sets it at once,
			// as a current stage when it ran here already); capped at 5 s, then opened anyway. A server stage that ran here already is
			// made current at once on arrival (not after StageConform's 3.5 s). The bye is preceded by `byewhy` (goodbye / engine /
			// lost). Default 1; 0: opened at once, as before.
			g.talkStageFirst = GetPrivateProfileIntA("Experimental", "TalkStageFirst", 1, ini) != 0;
			// (r740, gym batch-1214-0144 stall-mq204-40-talk; leg 13 batch-1214-0011) SetDialogueWithPlayer of a puppet seated or asleep in
			// a furniture left to talk ("Must Exit to Talk", MNAM bit 27: GreybeardMeditate, every Greybeard seat; the HH beds), at a
			// conversation's open and its end, answers the engine's must-exit test "no": the engine asked the restrained puppet to get up (it
			// never does) and queued the conversation, so no menu ever showed with seated Arngeir. Talk.cpp MustExitThunk, PuppetRules.h
			// MustExitAnswer. VR only (the hooked call is SkyrimVR 1.4.15's). ([Experimental] TalkSeatedPuppet is gone: productionized by r760,
			// the hook is always installed where the build matches; its off path, the engine's answer with no hook, is gone.)

			// the world host's NPC sample leaves out the NPCs the server drives (`shieldkin.npc server`: the inn's, the streamed exteriors',
			// the ride's horses, the story's alias-held actors): it echoed them back, and the server made the host their owner and relayed
			// the echo beside its own stream (mq-run round 41, the ride's 000BB971). The off-switch samples them as before (replicas only).
			g.hostSkipsServerNpcs = GetPrivateProfileIntA("Experimental", "HostSkipsServerNpcs", 1, ini) != 0;
			// while the server runs the story, a world encounter this game's own Story Manager starts (a location change here, its aliases
			// filled from this game's surroundings) is stopped at once: the other games have no such encounter (EncounterRules.h; mq-run
			// round 47, leg 1's WE01 / WEJS24). One the server started (it set a stage of it) is kept. The off-switch lets it run as before.
			g.ownEncountersStop = GetPrivateProfileIntA("Experimental", "OwnEncountersStop", 1, ini) != 0;
			// (r886, 12-20; roadmap categories 3 and 4: default-deny) ANY quest this game's own engine starts while the server runs the story
			// (its Story Manager on a location change, an item, a kill; a script of its own) is stopped after a 3 s grace unless the server
			// started it (a stage, Quest.Start / SetStage, its ledger): EncounterRules.h OwnQuestStart. The server's Story Manager runs those
			// events and tells every game what it started (story.rs SK_SM_START_RELAY). The two allow-lists above stay as the fast path.
			// Default 1; 0 is the off-switch (the old allow-lists only).
			g.ownQuestStartsStop = GetPrivateProfileIntA("Experimental", "OwnQuestStartsStop", 1, ini) != 0;
			// (r960, 12-22) this game's world report lists the quests that run in it (StageRule.h Running), at stage 0 too. Before, a stopped
			// quest was reported running at its last stage and a quest running at stage 0 was not reported. Default 1; 0 is the old report.
			g.questReportRuns = GetPrivateProfileIntA("Experimental", "QuestReportRuns", 1, ini) != 0;
			// (r960) the server's Quest.Stop also ends this game's retries of a stage it had told (Quests.cpp RetryStarts): a quest told its last
			// stage and stopped at once was not running 3 s later, so its stage was set again and started the stopped quest. 0: as before.
			g.questStopEndsRetry = GetPrivateProfileIntA("Experimental", "QuestStopEndsRetry", 1, ini) != 0;
			// (r888, 12-20; default-deny row 2, docs/design/object-scripts.md section 4) a placed reference's cell setup (OnLoad, OnCellAttach,
			// OnCellLoad) is dropped by this game's VM once the server said it runs it (`shieldkin.setup runs 1`): the server runs every such
			// event for the party and sends its calls to every game (sk-papyrus host.rs cell_load_except). SetupRules.h DropOwnSetup. Default 1;
			// 0 is the off-switch (each game runs its own copy as well, as before).
			g.ownSetupScriptsStop = GetPrivateProfileIntA("Experimental", "OwnSetupScriptsStop", 1, ini) != 0;
			g.ownTrapSetup = GetPrivateProfileIntA("Experimental", "OwnTrapSetup", 1, ini) != 0;  // (r978)
			g.ownEventScriptsStop = GetPrivateProfileIntA("Experimental", "OwnEventScriptsStop", 1, ini) != 0;  // (r975)
			g.ownGraphEventsStop = GetPrivateProfileIntA("Experimental", "OwnGraphEventsStop", 1, ini) != 0;  // (r1082, 12-27)
			g.ownUseScriptsStop = GetPrivateProfileIntA("Experimental", "OwnUseScriptsStop", 1, ini) != 0;  // (r974)
			// (r992, 12-24) [Experimental] ToldUseNotOurs, default on; 0: as before. The engine's activate event for a face the server told
			// this game to show (a puzzle pillar turned as told: Doors.cpp Apply, arbitration::ActivateAsTold) is not our player's use. Origin:
			// build 460b's probe-r974-lever-one-run crashed all three games (ShieldKin-crash.txt 24 Dec 04:36Z): the event's sink took the told
			// activation for our player's, erased the told state Apply was still reading, and would have told the face back as this game's word.
			g.toldUseNotOurs = GetPrivateProfileIntA("Experimental", "ToldUseNotOurs", 1, ini) != 0;
			// (r1000, 12-24) [Experimental] RotorByWord, default on; 0: as before. A puzzle ring or pillar our player presses turns on this screen
			// as on every other, by the server's face and at once (RotorRules.h): our use does not drop the face told, a face told waits for
			// the ring's own load only, and the next face follows a turn that worked without a wait. Origin: probe-r975-claw-door-one-run on
			// dev/r994d, 24 Dec 11:58: each presser's own ring stood still for 8 to 11 s (r992j-grants, class O).
			g.rotorByWord = GetPrivateProfileIntA("Experimental", "RotorByWord", 1, ini) != 0;
			// (r1005, 12-24) [Experimental] SolvedByWord, default on; 0: as before. A claw door's keyhole is solved by the server's script and told
			// by its fact alone: the presser's game no longer tells the others its own Solved (Doors.cpp Tell, RotorRules.h). Origin: probe-r975-
			// claw-door-one-run on dev/r1000, 24 Dec 16:53Z: "doors: 0004E2B9 Solved 1 0 here: told the others" in the presser's game.
			g.solvedByWord = GetPrivateProfileIntA("Experimental", "SolvedByWord", 1, ini) != 0;
			// (r994, 12-24) [Experimental] GrantLands, default on; 0: as before. What the server grants our player is given by a call that works
			// (an item by the engine's own add, the rest by the script's function with the parameter's own type) and is remembered and
			// acknowledged only once it is seen there on a later frame; one that is not there stays owed (GrantRules.h). Origin: probe-r994-
			// grant-lands on dev/r992, 24 Dec 08:20: three item grants "applied" and acknowledged in three games, no pack held any of them.
			g.grantLands = GetPrivateProfileIntA("Experimental", "GrantLands", 1, ini) != 0;
			// (r994, 12-24) [Experimental] ScriptArgTypes, default on; 0: as before. An object in a script call the server sends (and the bots'
			// walk call) is packed as the type the function declares, not as the form's own (ScriptArgRules.h): the VM refuses the latter when
			// the parameter is a parent type. Origin: "Type mismatch for argument 1." about 5 times every 10 s in every game.
			g.scriptArgTypes = GetPrivateProfileIntA("Experimental", "ScriptArgTypes", 1, ini) != 0;
			g.ownRackTriggersStop = GetPrivateProfileIntA("Experimental", "OwnRackTriggersStop", 1, ini) != 0;  // (r955)
			// (r890, 12-20; roadmap category 8, docs/re/CRIME.md 4) the theft is the server's: in a session this engine's StealAlarm returns
			// before it builds a crime, a warning or an alarm (StealAlarm.cpp); the server judges every granted take of an owned reference on its
			// own detection (theft.rs SK_SERVER_THEFT) and the thief's bounty comes as its fact. Default 1; 0 is the off-switch (the engine's).
			g.blockStealAlarm = GetPrivateProfileIntA("Experimental", "BlockStealAlarm", 1, ini) != 0;
			// (r897, 12-20; roadmap category 8, docs/re/CRIME.md 3b) trespass is the server's: in a session this engine's TrespassAlarm returns
			// before it builds a crime or an alarm (TrespassAlarm.cpp); the server runs the place test, the warner and the warnings and puts the
			// trespass gold on the trespasser alone (trespass.rs SK_SERVER_TRESPASS). Default 1; 0 is the off-switch (the engine's).
			g.blockTrespassAlarm = GetPrivateProfileIntA("Experimental", "BlockTrespassAlarm", 1, ini) != 0;
			// (r898, 12-20; roadmap category 4, server-rs/src/hello.rs SK_SERVER_BARKS) an NPC's own lines are the server's: in a session this
			// engine never makes an actor but our player say a Hello or a (category, subtype) line (EngineBarks.cpp); the server says every
			// NPC's Hello for all games (idle chatter and combat barks: not the server's yet, silent). Default 1; 0 is the off-switch.
			g.blockEngineBarks = GetPrivateProfileIntA("Experimental", "BlockEngineBarks", 1, ini) != 0;
			// (r894, 12-20; roadmap category 8, docs/re/CRIME.md 3a) the pickpocket is the server's: in a session this engine's AttemptPickpocket
			// (its chance, its roll, the crime) does not run; the take is sent to the server (Pickpocket.cpp), which rolls on its seeded stream and
			// tells every game (pickpocket.rs SK_SERVER_PICKPOCKET). Default 1; 0 is the off-switch (the engine's roll).
			g.blockPickpocketRoll = GetPrivateProfileIntA("Experimental", "BlockPickpocketRoll", 1, ini) != 0;
			// (r1015, 12-24; class AC, ServerMadeRules.h ActId) what our player does to a character the server made at run time is told to the server by its
			// NetId. Each default 1 (headless: server_made_rules_test; tools/test/server_made_wire.py); 0 as before:
			// a talk with one no quest alias holds: was this engine's own dialogue, on one screen
			g.talkServerMade = GetPrivateProfileIntA("Experimental", "TalkServerMade", 1, ini) != 0;
			// (r1015, 12-24) a press on a living one: was not told, so its OnActivate ran on no server
			g.pressServerMade = GetPrivateProfileIntA("Experimental", "PressServerMade", 1, ini) != 0;
			// (r1049, 12-26) our press on a thing whose OnActivate this game drops is told from the activate event when the engine never calls
			// the base's Activate (headless: press_rules_test); 0: a blocked reference's press is told to nobody, as before
			g.pressFromEvent = GetPrivateProfileIntA("Experimental", "PressFromEvent", 1, ini) != 0;
			// (r1015, 12-24) a gift to one: was dropped here
			g.giftServerMade = GetPrivateProfileIntA("Experimental", "GiftServerMade", 1, ini) != 0;
			// (r1015, 12-24) its body's loot: had no key, so no claim, no take record, no quest item of the server's
			g.lootServerMade = GetPrivateProfileIntA("Experimental", "LootServerMade", 1, ini) != 0;
			// (r1015, 12-24; the hard rule, class AC) the offending gesture held at an NPC started its combat in this game's own engine. With 1,
			// in a session, the server is asked and decides (servermade.rs SK_SERVER_PROVOKE): its fight, on every screen. Default 1 (headless:
			// server_made_rules_test; tools/test/server_made_wire.py); 0: this engine's StartCombat, as before.
			g.provokeTold = GetPrivateProfileIntA("Experimental", "ProvokeTold", 1, ini) != 0;
			// a replica the owner's stream says is fighting (kNpcCombat) is given no seat: Alvor entered into his forge and let go every 10-80 s
			// in Freya's game while he fought the host, then the crash at +0D99E30 in his graph's job (mq-run round 47). The off-switch seats as before.
			g.noSeatInCombat = GetPrivateProfileIntA("Experimental", "NoSeatInCombat", 1, ini) != 0;
			// our player's HandleHit on a calm NPC with nothing drawn and no attack under way is a bump, not an assault (AssaultRules.h
			// AccidentalBlow; mq-run leg 1's Alvor strike, four runs). The off-switch lets the engine call it an assault as before.
			g.noUndrawnAssault = GetPrivateProfileIntA("Experimental", "NoUndrawnAssault", 1, ini) != 0;
			// a story furniture's use (a furniture whose own script sets a stage: MQ101's bridge lever 000945B9, defaultSetStageActSCRIPT 490;
			// MQ302's council chairs) is held back for the server's grant even with Arbitration=0, so the server runs its OnActivate and the
			// stage is the server's (main.rs story_grant_deeds `held ... furn`; mq-run round 55). Off by default until a leg shows it in game.
			// (r879, 12-20: default ON, =0 off) r877's switch census: leg 00 ran it on, ship had it off; ship = leg now. Off is still the
			// server's 490 (the pull goes as a press, playeruse.rs; a game's report of 490 is refused: tests/r879_lever_press.rs), but the
			// pulling game's engine plays its own copy of the lever's script first.
			g.holdStoryFurniture = GetPrivateProfileIntA("Experimental", "HoldStoryFurniture", 1, ini) != 0;
			// (mq-run round 56, the leg-9 crash: docs/re/crash-mq203-guard-crime-dialogue.md) the save's own crime state coming back after the
			// load's conform is never told as our campaign fact (BountyWatch::Seen; Freya's save's Whiterun 1050 became the campaign's and a
			// guard came to arrest her). The off-switch reports it as before.
			g.saveBountyGuard = GetPrivateProfileIntA("Experimental", "SaveBountyGuard", 1, ini) != 0;
			// (mq-run round 162) a new run of the server: our crime state is conformed again to its ledger (sp::BountyWatch::NewRun), so a load
			// that raced a gym fresh start's restart never keeps the old run's bounty. Off: the load's conform only, as before.
			g.bountyRerunConform = GetPrivateProfileIntA("Experimental", "BountyRerunConform", 1, ini) != 0;
			// a replica whose current package is the engine's crime alarm (an AlarmPackage its own process made, FF...) has its alarm and fight
			// stopped before it is parked: its owner decides an arrest, never this game's copy (Npcs.cpp Parked; guard 0001B744's FF000BC3
			// walked him up to Freya with the crime forcegreet in a game where he was the host's replica, then the crash in the topic code).
			g.replicaAlarmGuard = GetPrivateProfileIntA("Experimental", "ReplicaAlarmGuard", 1, ini) != 0;
			// (mq-run round 57, leg 7's Delphine hostile in Freya's game only) a copy whose AI is elsewhere (a replica, the server's puppet), not a
			// guard, is no foe of our player for our own bounty with its faction alone (CrimeFactionWhiterun player-enemy by our crime): only a
			// witness's `hostile` fact or the server's fight makes it one, as in the other games (StatePipe.cpp TownCalm, Coop.h
			// CalmReplicaHostility). On, headless-green (coop_test); the off-switch keeps such a copy hostile as before.
			g.replicaCrimeCalm = GetPrivateProfileIntA("Experimental", "ReplicaCrimeCalm", 1, ini) != 0;
			// (mq-run round 58, the gap ReplicaCrimeCalm left) a guard's copy whose AI is elsewhere is no foe of our player for our own bounty
			// alone either: the guard's owner's engine decides (and streams it), and never applies our bounty to our body, so the hostility
			// was on the thief's screen only (Coop.h BountyMakesGuardFoe). On, headless-green (coop_test); off: round 57's rule.
			g.replicaGuardCalm = GetPrivateProfileIntA("Experimental", "ReplicaGuardCalm", 1, ini) != 0;
			// (mq-run round 424, FightWord.h; the client half of the server's round 422) hostility is the server's fight, never one engine's
			// faction flag: a bounty fact's player-enemy bit is not set in the engine (and a flag the engine set itself is cleared), an NPC
			// whose AI runs here and is no foe by the game's data (a crime-faction NPC) begins no fight on a player without the server's fight or a party fact (stopped after the grace, told the
			// server), and a blow is accepted wherever the server's fight with the striker exists. Default 1; 0: the flag follows the fact.
			g.serverFightWord = GetPrivateProfileIntA("Experimental", "ServerFightWord", 1, ini) != 0;
			// (mq-run round 445, GateGuide.h; the server's party gate, partygate.rs `Notice`) the hold of a box the party must enter together is
			// shown: inside, "Waiting for <names> (N s)"; awaited, "The party is waiting for you: <how far, which way>" and the countdown
			// (the eyes file's coop.gate, the bots' goal); cleared when it ends, and a straggler the bound moved is placed only ("You were
			// brought to your party": no heal, no get-up). Default 1; 0: no notice (the server's hold and move stand either way).
			// (round 475) the role is the server's `gaterole` when heard (in, last, moved, awaited, stuck; else inferred); "right here" only
			// within the box's reach in 3D, "N m above/below you" past it; stuck: "No safe spot to bring you: walk to your party", no
			// countdown; the end said to every role ("Party gate cleared" / "You were brought to your party").
			g.gateGuide = GetPrivateProfileIntA("Experimental", "GateGuide", 1, ini) != 0;
			// (round 447) the games follow the server's one clock (server-rs/src/tickclock.rs, 54 Hz): this game pings the server (kTimeSync,
			// with Delivery off too) and estimates its tick from the answers' tick (sk/net/ServerTick.h); the world clock's `time` says the tick
			// its days held at, so the time of day is the server's function of the estimated tick, the same on every screen whenever a game
			// joined and whatever its latency (Clock.cpp TargetNow). Default 1; 0, an old server (no tick) or no answer yet: from the
			// message's arrival, as before.
			g.serverTick = GetPrivateProfileIntA("Experimental", "ServerTick", 1, ini) != 0;
			// (mq-run round 448, GateGuide.h "the marker") a beam of light on the held box for the awaited player, and on each awaited mate for
			// those inside: the engine's temporary effect, a few seconds' life renewed while the hold lasts (off: the text alone). Needs GateGuide.
			g.gateMarker = GetPrivateProfileIntA("Experimental", "GateMarker", 1, ini) != 0;
			// (r832, 12-17) the hold's text follows the server's role: while the server says awaited (or stuck), never "right here", whatever
			// this game's own inside test says (GateGuide.h Decide; InShape's circles vs the engine's octagonal hull differ by up to 1.4
			// units at a turned box's face: nav-helgen-party-gate batch-1218-0407/96c3c152, Freya told "right here" 8 showings in a row
			// while awaited by 0010D966). Default 1 (=0 off): a step towards the box's middle instead.
			g.gateHereByRole = GetPrivateProfileIntA("Experimental", "GateHereByRole", 1, ini) != 0;  // (r832, 12-17; on since batch 452: nav-helgen-party-gate PASS with the three together, batch-1218-1227/100d4ed1, 0 "right here" while awaited)
			// (r832, 12-17) the ledger's door state (state class door) is put on with the engine's own open/close the frame it is due
			// (BGSOpenCloseForm::SetOpenState, StatePipe.cpp apply), as an enable fact is, not as a papyrus SetOpen queued behind the
			// world's commands (batch-1218-0407/96c3c152: door 0010757B 1.07-1.6 s late on every game behind ~20-25 story commands; a
			// locked door keeps the queued path). Default 1 (=0 off).
			g.doorFactDirect = GetPrivateProfileIntA("Experimental", "DoorFactDirect", 1, ini) != 0;  // (r832, 12-17; on since batch 455 with SK_FACT_GRID_CELL and SK_DESYNC_ASK_DUE: the longest wrong in both Helgen drills 0.33 / 0.52 s, 2-4.4 s before)
			// (r843, 12-18) another player's body opened a door in this game alone, as this game's engine walked it into the shut door, and nothing
			// put it back: the sprint gate 0003FAFB 280 s on the host's screen (batch-1218-1726/f86f7106), Helgen's tower door 0010757B 47 s on
			// Bjorn's (batch-1218-1250/064698a9). BodyUsesNoDoor: the door's engine Activate by a body is refused (Arbitration.cpp, the cause).
			// BodyDoorPutBack: a door or lock a body moved all the same goes back to the ledger's after kDriftGrace, as a replica NPC's does
			// (sk/net/StatePipe.h PuppetDrift; the net under it). Both default 1 since r1045 (=0 off): nav-helgen-keep on build 467 had both off, and
			// 000F8239 stood open on all three screens, 24 s to the end, shut on the server.
			g.bodyUsesNoDoor = GetPrivateProfileIntA("Experimental", "BodyUsesNoDoor", 1, ini) != 0;    // (r843, 12-18; on since r1045, 12-25)
			g.bodyDoorPutBack = GetPrivateProfileIntA("Experimental", "BodyDoorPutBack", 1, ini) != 0;  // (r843, 12-18; on since r1045, 12-25)
			// (r1045, 12-25) the same put-back where BodyDoorPutBack still left a door wrong: one the ledger has no value of yet, and a causer-less
			// change refused as an echo while the ledger says otherwise (sk/net/StatePipe.h NotToldPutBack). Default 1 (=0 off).
			g.doorPutBackWhole = GetPrivateProfileIntA("Experimental", "DoorPutBackWhole", 1, ini) != 0;  // (r1045, 12-25)
			// (r1045, 12-25) the ledger's door is put on over a swing the wrong way that has stood still (a far door's: sk/net/StatePipe.h SwingStalled;
			// 000A8987 open on every screen 25.6 s after the server shut it). Default 1 (=0 off: it waits for the swing's end, however long).
			g.doorStalledSwing = GetPrivateProfileIntA("Experimental", "DoorStalledSwing", 1, ini) != 0;  // (r1045, 12-25)
			// (r1126, 12-29) DoorSwingSince default 1: a swing that already stood still when the ledger's first word of that door came is stalled at once
			// (sk/net/StatePipe.h SwingFrom); 0: its 1.5 s start at that word.
			g.doorSwingSince = GetPrivateProfileIntA("Experimental", "DoorSwingSince", 1, ini) != 0;  // (r1126, 12-29)
			// (r1126, 12-29) MenuPassFacts default 1: the state pipeline runs in the menu pass too (Plugin.cpp MenuPass), so a game under a pausing menu
			// goes on applying the server's facts and sending its digests (new game, 459: 000B8EE1 set here at once, answered for 9.8 s later, when the
			// race menu closed); 0: both wait for the menu to close.
			g.menuPassFacts = GetPrivateProfileIntA("Experimental", "MenuPassFacts", 1, ini) != 0;  // (r1126, 12-29)
			// (r1126, 12-29) DoorLedgerWins default 1: a waiting word of the story's on a door or its lock is dropped when the server's fact says otherwise, and
			// our own SetOpen for it does not file it anew (sk/net/StatePipe.h StoryWantStands; gate 000AA79F shut by the server and opened again here
			// every 1.5 s, 3.5 s wrong, probe-r891-idle-marker); 0: it is, for ever.
			g.doorLedgerWins = GetPrivateProfileIntA("Experimental", "DoorLedgerWins", 1, ini) != 0;  // (r1126, 12-29)
			// (r967, 12-22) DeathWordKnown default 1; 0: the server's death fact and `killed` that come before its stream's dead flag are not
			// asked, and the server's own deaths are named (and noted for a put-back) as this engine's.
			g.deathWordKnown = GetPrivateProfileIntA("Experimental", "DeathWordKnown", 1, ini) != 0;  // (r967, 12-22)
			// (r940, 12-21; hardening-exit.md 1.1) an NPC dead in this game whose death the server refused (or whose stream has it alive) is
			// put back by the engine's own Actor::Resurrect (inventory kept), at the server's place, with the server's health, restrained as a
			// puppet in the same call (PuppetRules.h RefusedDeathRule, Npcs.cpp PutBackRefused). Off: it stays dead on this screen, but for
			// the Story Guardian's `story` word. Default 0 until probe-r940-refused-death shows it in the game.
			g.refusedDeathPutBack = GetPrivateProfileIntA("Experimental", "RefusedDeathPutBack", 0, ini) != 0;  // (r940, 12-21)
			// (r940, 12-21; hardening-exit.md 3.3) no game tells an NPC's use of a door, lever or gate, and the world host's [Party] settings are
			// not the party's: the server decides both (PuppetRules.h TellsNpcUse, SendsPartySettings; Doors.cpp, Quests.cpp, Coop.cpp). With it
			// on, a [Party] key changed in the host's ini reaches nobody: the server's own settings stand (--party-settings, campaign.txt `party=`)
			// and are told to every game. (r966) Also: the host's game runs no stage fragment of a quest the server has not named and never says
			// `ran` (PuppetRules.h DropQuestFragment, HostSaysRan), and captures no gift (Grants.cpp Authority). 0 goes with the server's
			// SK_SERVER_STARTS=0, SK_GRANTS_SERVER_ONLY=0 and SK_PARTY_SETTINGS_SERVER=0. HostNpcDoorsOwnOnly goes with it.
			g.noHostWords = GetPrivateProfileIntA("Experimental", "NoHostWords", 1, ini) != 0;  // (r940, 12-21; default 1: r966, 12-22)
			// (r837, 12-18) the story's world effects (Quests.cpp ApplyWorldEffects: Helgen's tower wall "Open" at MQ101DragonAttack 40) go on
			// again after every load: a load rebuilds the reference's 3D (its graph starts over) while the effect stays marked applied, because
			// the frame never ran while it was unloaded (the loading screen). batch-1218-1151/100d4ed1: two scenes, one 'Open' line per game.
			// (That scene's "no way on the navmesh" was NOT this: the fresh server took the games' old world, oldworld.rs.) Proven with it:
			// batch-1218-1439/91c0f5d1, two 'Open' lines per game, both Helgen drills PASS. On since batch 452; =0 off.
			// (r1082, 12-27) that effect waits until its stage has run (PuppetRules.h WorldEffectDue): the attack's 50 comes before its 40, and at
			// 50 every game bit the wall in 45 s before the server. Default 1; 0: at any stage numbered 40 or more
			g.worldEffectOnDone = GetPrivateProfileIntA("Experimental", "WorldEffectOnDone", 1, ini) != 0;  // (r1082, 12-27)
			g.worldEffectsAfterLoad = GetPrivateProfileIntA("Experimental", "WorldEffectsAfterLoad", 1, ini) != 0;  // (r837, 12-18)
			// (r883, 12-20) after a load the server asks which value this game's save put on each subject it holds a value of and no game reports
			// on the wire (a placed door's lock, the clock: `shieldkin.savetruth ask`); this game answers what its engine shows (`have`), and puts
			// on any differing value the server tells back once (`tell`; server-rs/src/savetruth.rs, SK_KINDS_DIGEST). Default 1 (=0 off).
			g.kindsDigest = GetPrivateProfileIntA("Experimental", "KindsDigest", 1, ini) != 0;  // (r883, 12-20)
			// (mq-run round 59, round 58's gap) while the server holds MQ105's push trial (it told this game one of its phantoms, 0002F2DC under a
			// server NetId), a phantom this game's own Greybeard summoned (his AI runs here; an FF-range actor on this screen only) is put away;
			// one summoned before the server's arrives is held back up to 10 s, then shown again if none came (PhantomRules.h, Quests.cpp
			// KeepPhantoms). On, headless-green (phantom_rules_test); off: the engine's own phantom stays.
			g.serverPhantomsOnly = GetPrivateProfileIntA("Experimental", "ServerPhantomsOnly", 1, ini) != 0;
			// (r1063, 12-26) a quest that stands at another stage here than the server's ledger is said to the server, and again once it is back
			// (`shieldkin.stage shows`), so its tracker can name it and time it (server stageshown.rs). Sets nothing. Default 1; 0: as before, silent
			g.stageShown = GetPrivateProfileIntA("Experimental", "StageShown", 1, ini) != 0;
			// (r1063, 12-26) no script of a push trial phantom runs in this game's VM, the server's body here included (PhantomRules.h DropScript):
			// batch-1226-0417, each game's own copy counted its player's shouts and set MQ105 90 with the server's trial at two. Default 1; 0: as before
			g.phantomScriptServer = GetPrivateProfileIntA("Experimental", "PhantomScriptServer", 1, ini) != 0;
			// (r1065, 12-26) no engine event reaches a script of a quest the server runs, or of its aliases, in this game's VM (StoryScriptRules.h):
			// MQ105ShoutTargetScript set 25 and 140 in each game by itself. Default 1 (server test r1065_story_scripts.rs); 0: as before
			g.storyScriptsServer = GetPrivateProfileIntA("Experimental", "StoryScriptsServer", 1, ini) != 0;
			// (r1085, 12-27)
			g.storyScriptsEveryQuest = GetPrivateProfileIntA("Experimental", "StoryScriptsEveryQuest", 1, ini) != 0;
			// (r1085, 12-27)
			g.stagePutBackNow = GetPrivateProfileIntA("Experimental", "StagePutBackNow", 1, ini) != 0;
			// a fight the story starts on a quest's created actor is the server's (it makes the actor under its own NetId and fights it):
			// this game puts its own engine's copy of that alias's actor away when the server says it holds the alias
			// (ShieldKin.ServerHolds; mq-run round 37, MQ101's trophy room prisoners). The off-switch keeps the game's own copy.
			g.storyFoesServer = GetPrivateProfileIntA("Experimental", "StoryFoesServer", 1, ini) != 0;
			// ([Experimental] WorldEffectsHost, r833: proven in game 12-18 and removed; a puppet world host applies the story's world
			// effects as a guest does: PuppetRules.h WorldEffectWanted)
			{
				char buf[32]{};
				GetPrivateProfileStringA("Vote", "HoldDim", "0.5", buf, sizeof(buf), ini);
				g.holdDim = (std::min)(1.0f, (std::max)(0.0f, static_cast<float>(std::atof(buf))));
			}
			{
				char buf[32]{};
				GetPrivateProfileStringA("Vote", "HoldVignette", "0.4", buf, sizeof(buf), ini);
				g.holdVignette = (std::min)(1.0f, (std::max)(0.0f, static_cast<float>(std::atof(buf))));
			}
			return g;
		}();
		return s;
	}
}
