//! (r899) The server says the NPCs' barks: idle chatter and the combat lines, as it says their Hellos (hello.rs, r898). Before r899 the
//! client's BlockEngineBarks kept every game's engine from saying an NPC's (category, subtype) line while the server said only the
//! Hello: in a session NPCs were silent in a fight and never chattered. Now:
//!
//! - **What is said** is the Story Manager's (category, subtype) pick (sk-sim `Talks::bark` -> `dialogue::story_pick`, SE 31725), its
//!   conditions run on the server; a condition the server does not serve leaves the bark unsaid and counted (`dlg: bark: .. not
//!   decided`), never guessed. The line goes to every game in the NPC's space as one `ShieldKin.Show` (kind 6 say, present.rs): every
//!   game plays the same line from the same NPC (client Talk.cpp `SayLine`, the Papyrus Say with the server's info forced).
//! - **When** (sk-sim `ai::barks`, docs/re/AI.md 14.11): idle chatter (7, 94) by SE 38601's chatter timer (hello.rs, `GreetClock`);
//!   Attack / PowerAttack / Bash (3, 26..28) on a swing of an NPC the server's fight runs (fights.rs), behind SE 43467's shared timer
//!   (fCombatDialogueAttackMin/MaxElapsedTime 5 / 10); Hit (3, 29) by the victim at its attacker when SE 37633's test passes; Death
//!   (3, 33) once when the server kills it (SE 38352). None while the NPC's voice plays (its last bark's speech time, line_secs.txt;
//!   a line with no speech time is not said: its voice gate could not be judged after it, counted).
//! - **The client's allow-list** (`allow_list`): sent to every game at join (`shieldkin.barks allow ..`); a game's BlockEngineBarks
//!   blocks its engine's own line only for a (category, subtype) the server says, so a class the server does not say yet (the
//!   detection lines, flee, taunt, NPC-to-NPC chatter) stays the engine's own and nothing goes silent.
//!
//! Stand-ins, named: the listener distance (SE 43467: the voice's max distance x fCombatDialogue<sub>DistanceMult) is not applied (the
//! dialogue voice's max distance, default object +0x4B8's descriptor, is not read; FLT_MAX when that object is absent); a target that
//! is not a player reads the nearest player in the space (the engine has one player); fCombatSpeakAttackChance has no reader on the
//! traced paths and is not applied; Death is not queued behind a playing line (SE 38354 queues it): it is said at once.
use sk_sim::ai::barks::{self as rules, CombatBarks, BARKS};
use sk_sim::rng::{stream, Rolls};
use std::collections::BTreeMap;

fn switch(name: &str) -> bool {
    std::env::var(name).map_or(true, |v| v != "0")
}

/// (r899) SK_SERVER_CHATTER (default on; =0 off: idle chatter is no one's, as before r899): the server decides and says idle chatter.
pub fn chatter_on() -> bool {
    switch("SK_SERVER_CHATTER")
}

/// (r899) SK_SERVER_COMBAT_BARKS (default on; =0 off): the server says Attack, PowerAttack, Bash, Hit and Death lines of the NPCs its
/// fights run.
pub fn combat_on() -> bool {
    switch("SK_SERVER_COMBAT_BARKS")
}

/// (r899) SK_BARK_ALLOW_LIST (default on; =0 off: no list is sent, a game blocks every NPC line as r898's BlockEngineBarks did): the
/// classes the server says, sent at join, are the only ones a game's engine is kept from saying.
pub fn allow_list_on() -> bool {
    switch("SK_BARK_ALLOW_LIST")
}

/// (r1092, 12-27) SK_BARK_WAITS_LINE (default on; =0 off: a Hello, chatter or combat line is said over the line the NPC is speaking): an NPC
/// says nothing of its own while its voice plays a line the server had it say in a conversation (SE 38601's early out "the actor's
/// voice playing", docs/re/AI.md 14.3). Build dev474a: Delphine's goodbye 00032908 lasts 12.98 s and ends the conversation when it
/// starts; her Hello was said over it 2.6 s in. The engine's Papyrus Say takes the voice from the dialogue menu's line, whose end then
/// never comes: the talker's menu stayed open and the next talk with her opened empty (AI.md 42).
pub fn waits_line_on() -> bool {
    switch("SK_BARK_WAITS_LINE")
}

/// (r1092) What a line said in the talker's dialogue menu may run past its speech time, s: the delivery, the wait for the vote's box, the
/// world's speeding up after a vote and the engine's padding between responses. An allowance, not an engine rule: dev474a's lines
/// ended 0.09, 0.38 and 0.45 s past their line_secs.txt time.
pub const LINE_TAIL: f64 = 1.0;

/// The (category, subtype) lines the server says now, by its switches: the client blocks exactly these (its engine's own).
pub fn allow_list() -> Vec<(u8, u16)> {
    let mut v = Vec::new();
    if crate::hello::barks_on() {
        v.push((sk_sim::ai::dialogue::CAT_MISC, sk_sim::ai::dialogue::SUB_HELLO));
    }
    if chatter_on() {
        v.push((sk_sim::ai::dialogue::CAT_MISC, sk_sim::ai::dialogue::SUB_IDLE));
    }
    if combat_on() {
        v.extend(rules::SERVER_SAID.iter().map(|&s| (rules::CAT_COMBAT, s)));
    }
    v
}

/// The join message's payload: `allow <cat>:<sub> ..` (an empty list blocks nothing).
pub fn allow_payload() -> String {
    let mut s = "allow".to_string();
    for (c, sub) in allow_list() {
        s.push_str(&format!(" {c}:{sub}"));
    }
    s
}

pub const NS: &str = "shieldkin.barks";

/// The barks' gates per NPC (the server's time, s).
#[derive(Default)]
pub struct Barks {
    clocks: BTreeMap<u32, CombatBarks>,
    voice_until: BTreeMap<u32, f64>,
    /// (r1092) the line of a conversation each NPC says: (info, when it was said); `held_said`: its held Hello is in the log already
    speaking: BTreeMap<u32, (u32, f64)>,
    held_said: std::collections::BTreeSet<u32>,
    secs: Option<BTreeMap<u32, f32>>,
    rolls_n: u64,
    pub asked: u64,
    pub said: u64,
    pub gated: u64,
    pub no_time: u64,
    /// (r1092) lines of conversations whose speech holds the NPC's own lines back
    pub lines: u64,
}

impl Barks {
    pub fn new() -> Barks {
        Barks::default()
    }

    /// The speech times (line_secs.txt: the per-build export, else the catalogue's), read once.
    fn secs(&mut self) -> &BTreeMap<u32, f32> {
        self.secs.get_or_insert_with(|| {
            let p = std::env::var("SK_CELL_CACHE").ok().map(|d| std::path::Path::new(&d).join("line_secs.txt")).filter(|p| p.exists()).or_else(|| crate::simhost::find_catalog("line_secs.txt"));
            let t = p.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
            crate::papyrus::scenes::parse_line_secs(&t).any
        })
    }

    /// For tests: the speech times given.
    pub fn with_secs(text: &str) -> Barks {
        Barks { secs: Some(crate::papyrus::scenes::parse_line_secs(text).any), ..Barks::default() }
    }

    fn rolls(&mut self, npc: u32) -> Rolls {
        self.rolls_n += 1;
        Rolls { seed: 0x6261_726b, entity: npc, stream: stream::AI, tick: self.rolls_n, n: 0 }
    }

    /// May `npc` bark `sub` now (SE 43467's timer, SE 37633's Hit test with the blow's `damage` over its `health`, its voice)? A
    /// combat bark the server does not say is never asked.
    pub fn may_combat(&mut self, npc: u32, sub: u16, hit: Option<(f32, f32)>, now: f64) -> bool {
        if !combat_on() || !rules::SERVER_SAID.contains(&sub) {
            return false;
        }
        let voice = self.voice_until.get(&npc).is_some_and(|&t| now < t);
        let clock = self.clocks.entry(npc).or_default();
        let ok = clock.may(sub, now as f32) && (sub == rules::SUB_DEATH || !voice);
        let ok = ok && match (sub, hit) {
            (rules::SUB_HIT, Some((damage, health))) => {
                let mut r = self.rolls(npc);
                rules::hit_says(&BARKS, damage, health, &mut r)
            }
            (rules::SUB_HIT, None) => false,
            _ => true,
        };
        if ok {
            self.asked += 1;
        } else {
            self.gated += 1;
        }
        ok
    }

    /// (r1092, SK_BARK_WAITS_LINE) The lines of a talk server's flush, told to every game at `now`: each NPC's voice plays its line for its
    /// speech time (line_secs.txt) and `LINE_TAIL`. A new line takes the voice over from the last one (the player picked on); the lines
    /// of one flush follow each other. A line with no speech time holds nothing back (counted).
    pub fn note_lines(&mut self, outs: &[crate::talk::Out], now: f64) {
        if !waits_line_on() {
            return;
        }
        for o in outs.iter().filter(|o| o.name == "line" && o.to.is_none()) {
            let w: Vec<&str> = o.payload.split_whitespace().collect();
            let hex = |i: usize| w.get(i).and_then(|x| u32::from_str_radix(x, 16).ok());
            let (Some(npc), Some(info)) = (hex(2), hex(4)) else { continue };
            let Some(secs) = self.secs().get(&info).copied() else {
                self.no_time += 1;
                continue;
            };
            let from = match self.speaking.get(&npc) {
                Some(&(_, at)) if at == now => self.voice_until.get(&npc).map_or(now, |t| t - LINE_TAIL),
                _ => now,
            };
            self.voice_until.insert(npc, from + secs as f64 + LINE_TAIL);
            self.speaking.insert(npc, (info, now));
            self.held_said.remove(&npc);
            self.lines += 1;
        }
    }

    /// (r1092) Does the NPC's voice play now (a bark of its own, or a line of a conversation)? Then it greets no one (SE 38601). False with
    /// SK_BARK_WAITS_LINE=0: a Hello never looked at the voice before.
    pub fn voice_plays(&self, npc: u32, now: f64) -> bool {
        waits_line_on() && self.voice_until.get(&npc).is_some_and(|&t| now < t)
    }

    /// (r1092) The Hellos `npcs` were due and kept back for their voice: one log line for each line waited for.
    pub fn say_held(&mut self, npcs: &[u32], now: f64) {
        for &npc in npcs {
            if let (Some(&(info, _)), Some(&t)) = (self.speaking.get(&npc), self.voice_until.get(&npc)) {
                if self.held_said.insert(npc) {
                    println!("dlg: voice: {npc:08X}'s Hello waits {:.1} s: its line {info:08X} is still being said (SK_BARK_WAITS_LINE)", t - now);
                }
            }
        }
    }

    /// Idle chatter's voice gate (its timer is hello.rs's).
    pub fn may_chatter(&self, npc: u32, now: f64) -> bool {
        !self.voice_until.get(&npc).is_some_and(|&t| now < t)
    }

    /// The talk server's answer: `info` was picked for `npc`'s (category, `sub`) bark at `now`. True: say it (its timer restarts, its
    /// voice plays for the line's speech time); false: it has no speech time (not said, counted).
    pub fn picked(&mut self, npc: u32, category: u8, sub: u16, info: u32, now: f64) -> bool {
        let Some(secs) = self.secs().get(&info).copied() else {
            self.no_time += 1;
            return false;
        };
        self.voice_until.insert(npc, now + secs as f64);
        if category == rules::CAT_COMBAT {
            let mut r = self.rolls(npc);
            self.clocks.entry(npc).or_default().said(&BARKS, sub, now as f32, &mut r);
        }
        self.said += 1;
        true
    }

    /// A dead NPC's timers stay (its Death line is said once); forget NPCs no longer known.
    pub fn retain(&mut self, live: impl Fn(u32) -> bool) {
        self.clocks.retain(|&n, c| c.death_said || live(n));
        self.voice_until.retain(|&n, _| live(n));
        self.speaking.retain(|&n, _| live(n));
        self.held_said.retain(|&n| live(n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r899_the_allow_list_names_what_the_server_says() {
        let p = allow_payload();
        assert!(p.starts_with("allow"));
        assert!(p.contains(" 7:79") && p.contains(" 7:94") && p.contains(" 3:26") && p.contains(" 3:33"), "{p}");
        assert!(!p.contains(" 5:"), "the detection lines are not the server's yet: {p}");
    }

    #[test]
    fn r899_an_attack_bark_waits_its_timer_and_the_voice() {
        let mut b = Barks::with_secs("L 00000AAA 2.000 voice=2\n");
        assert!(b.may_combat(0x10, rules::SUB_ATTACK, None, 0.0));
        assert!(b.picked(0x10, 3, rules::SUB_ATTACK, 0xAAA, 0.0));
        assert!(!b.may_combat(0x10, rules::SUB_HIT, Some((50.0, 100.0)), 1.0), "its voice plays 2 s");
        assert!(b.may_combat(0x10, rules::SUB_HIT, Some((50.0, 100.0)), 2.5), "a heavy blow barks once the voice ended");
        assert!(!b.may_combat(0x10, rules::SUB_ATTACK, None, 4.9), "5..10 s between attack lines");
        assert!(b.may_combat(0x10, rules::SUB_ATTACK, None, 10.1));
        assert!(!b.picked(0x10, 3, rules::SUB_ATTACK, 0xBBB, 11.0), "no speech time: not said");
        assert_eq!(b.no_time, 1);
    }

    #[test]
    fn r1092_the_lines_of_a_conversation_hold_the_npcs_voice_for_their_speech_time() {
        if !waits_line_on() {
            return; // (the off case: r1092_goodbye_second_half.rs, a process of its own)
        }
        let line = |conv: u32, step: u32, info: &str| crate::talk::Out { to: None, name: "line", payload: format!("{conv} {step} 00000010 000328EE {info}") };
        let mut b = Barks::with_secs("L 00000AAA 13.000 voice=13\nL 00000BBB 2.000 voice=2\n");
        assert!(!b.voice_plays(0x10, 0.0));
        b.note_lines(&[line(4, 4, "00000AAA v7")], 100.0);
        assert!(b.voice_plays(0x10, 100.0) && b.voice_plays(0x10, 113.9) && !b.voice_plays(0x10, 114.1), "13 s and the tail");
        assert!(!b.may_chatter(0x10, 105.0) && !b.may_combat(0x10, rules::SUB_ATTACK, None, 105.0));
        assert!(b.may_combat(0x10, rules::SUB_DEATH, None, 105.0), "its death is said at once, as ever");
        assert!(!b.voice_plays(0x11, 105.0), "another NPC's voice is its own");
        // the player picked on before the line was over: the new line takes the voice
        b.note_lines(&[line(4, 5, "00000BBB")], 105.0);
        assert!(b.voice_plays(0x10, 107.9) && !b.voice_plays(0x10, 108.1));
        // two lines of one flush follow each other; a repeat told to one game alone is not said again
        b.note_lines(&[line(5, 1, "00000BBB"), line(5, 2, "00000BBB")], 200.0);
        assert!(b.voice_plays(0x10, 204.9) && !b.voice_plays(0x10, 205.1));
        b.note_lines(&[crate::talk::Out { to: Some(2), ..line(5, 2, "00000AAA") }], 206.0);
        assert!(!b.voice_plays(0x10, 206.0));
        // no speech time: nothing held back, counted
        b.note_lines(&[line(6, 1, "00000CCC")], 300.0);
        assert!(!b.voice_plays(0x10, 300.0) && b.no_time == 1);
    }

    #[test]
    fn r899_death_once() {
        let mut b = Barks::with_secs("L 00000AAA 2.000 voice=2\n");
        assert!(b.may_combat(0x10, rules::SUB_DEATH, None, 0.0));
        assert!(b.picked(0x10, 3, rules::SUB_DEATH, 0xAAA, 0.0));
        assert!(!b.may_combat(0x10, rules::SUB_DEATH, None, 9.0));
    }
}
