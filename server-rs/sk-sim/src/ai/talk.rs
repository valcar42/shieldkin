//! Conversations as the server runs them: a player's Talk, the server-decided greeting and topic menu, the chosen line
//! and the TopicInfo events that run its fragments (the engine's rules: `dialogue.rs`, docs/re/AI.md section 14). The
//! live server (server-rs/src/talk.rs) and the model gym drive this with the same requests, so both decide alike.
//!
//! - **One conversation per NPC.** The first Talk wins; a Talk from anyone else while it lasts is refused `Busy` with the
//!   holder. (The caller orders the requests of one moment deterministically; this module takes them in that order.)
//! - **Exactly once.** Each request carries its player's own sequence number. A request seen before (a lost reply, a
//!   duplicate, a resend after a reconnect) gets its first answer again (`Out::Repeat`) and changes nothing: no second
//!   line, no second fragment. A Talk from the holder with a new number resumes: the current line and menu again, again
//!   without fragments.
//! - **Fragments.** A line's Begin event when it is chosen (SetRootTopicInfo), its End event when the conversation moves
//!   on or ends (the engine sends End when the line has been spoken; the server has no audio clock, so "the next step"
//!   is when it is known to be over). A greeting said without the menu (a Goodbye with one response) gets both at once.
//! - **Unknowns.** A topic or greeting candidate whose pick reads a condition the server does not serve is left out of the menu
//!   or greeting and reported (`Out::Dropped`, for the server's log), never guessed; the conversation goes on with what is known
//!   (dialogue.rs `drop_unknown`). Once a line is said it is never taken back: whatever follows it, the line and its End are
//!   told to every game and the conversation either shows its next menu or ends, exactly once.
use super::conditions::{CondEnv, FormId, Unsupported};
use super::dialogue::{self, After, Dialogue, GameDate, MenuItem, State, Teller, TopicInfoEvent};
use super::sandbox::RefId;
use crate::rng::Rolls;
use std::collections::BTreeMap;

/// Who asks: the player's stable id (a pid: it survives reconnects) and the reference of its character.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Who {
    pub pid: String,
    /// the connection the answers go to (changes on a reconnect)
    pub conn: u16,
    pub player_ref: RefId,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// To every game: the NPC is in a conversation with this player (or free again: `End`).
    Talking { npc: RefId, conv: u32, holder: u16 },
    /// To every game: the NPC says this line (step = its place in the conversation).
    Line { conv: u32, step: u32, npc: RefId, topic: FormId, info: FormId },
    /// To the talker: the topics it may choose now.
    Menu { to: u16, conv: u32, step: u32, items: Vec<MenuItem> },
    /// To the asker: the NPC is talking with someone else.
    Busy { to: u16, seq: u32, npc: RefId, holder: u16 },
    /// To the asker: a request that cannot be served (no such conversation or topic, not yours).
    Refused { to: u16, seq: u32, why: &'static str },
    /// To every game: the conversation is over.
    End { conv: u32, npc: RefId },
    /// For the server's Papyrus VM: run the info's Begin or End fragment, `speaker` speaking.
    Fragment { info: FormId, speaker: RefId, event: TopicInfoEvent },
    /// To the asker: the answer it already had, sent again (no state changed).
    Repeat { to: u16, seq: u32, outs: Vec<Out> },
    /// For the server's log, sent to no game: a topic or candidate left out of this decision because its pick reads condition
    /// function `func` (held by record `form`), which the server does not serve.
    Dropped { func: u16, form: FormId },
}

/// What an idle Hello did (`Talks::hello`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hello {
    /// no Hello info passes (or the NPC is in a conversation): nothing said
    Nothing,
    /// the engine says this info (out of the server's scope: no fragment); not said by the server
    Ambient(FormId),
    /// the server said this story Hello to every game, its fragments run
    Story(FormId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conv {
    pub id: u32,
    pub npc: RefId,
    pub who: Who,
    pub step: u32,
    pub root_goodbye: bool,
    /// the line said last (its End event is due) and its topic
    pub line: Option<(FormId, FormId)>,
    pub menu: Vec<MenuItem>,
}

/// What the rules read: the data, the running quests in the Story Manager's order, the world, the calendar.
pub struct Ctx<'a> {
    pub d: &'a Dialogue,
    pub teller: &'a Teller,
    pub env: &'a dyn CondEnv,
    pub now: GameDate,
    /// Runs a line's fragment at the moment its event happens (the engine runs it there, before the conversation moves on),
    /// so the conditions of whatever follows read the world the fragment left. None: the fragments are only reported
    /// (`Out::Fragment`) and the caller runs them after the answer; a chain of lines that continue by themselves is then
    /// decided against the world as it was before any of them ran.
    pub on_fragment: Option<&'a dyn Fn(FormId, RefId, TopicInfoEvent)>,
}

impl Ctx<'_> {
    fn fragment(&self, info: FormId, speaker: RefId, event: TopicInfoEvent, out: &mut Vec<Out>) {
        if let Some(f) = self.on_fragment {
            f(info, speaker, event);
        }
        out.push(Out::Fragment { info, speaker, event });
    }
}

/// An invisible-Continue chain longer than this is cut: the engine's chain ends when the next line's conditions fail, which
/// needs the fragments to have run (`Ctx::on_fragment`); without them a line that sets the stage gating its own successor
/// would continue forever.
const MAX_CONTINUE: u32 = 24;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Talks {
    pub convs: BTreeMap<RefId, Conv>,
    pub next: u32,
    /// (pid, seq) -> the answer, for exactly-once
    pub seen: BTreeMap<(String, u32), Vec<Out>>,
    /// the engine's dialogue state (said, used, said recently)
    pub st: State,
}

/// The answers a repeat sends back to its asker: what was addressed to everyone, to it, and its own refusals.
fn for_asker(outs: &[Out]) -> Vec<Out> {
    outs.iter().filter(|o| !matches!(o, Out::Fragment { .. } | Out::Dropped { .. })).cloned().collect()
}

impl Talks {
    fn remember(&mut self, who: &Who, seq: u32, outs: &[Out]) {
        self.seen.insert((who.pid.clone(), seq), for_asker(outs));
    }

    /// The decision's left-out topics (`State::dropped`), reported.
    fn drained(&mut self, out: &mut Vec<Out>) {
        out.extend(self.st.take_dropped().into_iter().map(|u| Out::Dropped { func: u.func, form: u.form }));
    }

    fn repeat(&self, who: &Who, seq: u32) -> Option<Vec<Out>> {
        self.seen.get(&(who.pid.clone(), seq)).map(|outs| vec![Out::Repeat { to: who.conn, seq, outs: outs.clone() }])
    }

    /// The line `info` (of `topic`) becomes the conversation's current one: the previous one's End, this one's Begin
    /// (SetRootTopicInfo marks a do-all topic's info used), the Line to everyone.
    fn say(&mut self, cx: &Ctx, conv: &mut Conv, topic: FormId, info: FormId, out: &mut Vec<Out>) {
        if let Some((prev, _)) = conv.line.take() {
            dialogue::said(cx.d, &mut self.st, prev, TopicInfoEvent::End, &cx.now);
            cx.fragment(prev, conv.npc, TopicInfoEvent::End, out);
        }
        let ev = dialogue::set_root(cx.d, &mut self.st, info, &cx.now);
        cx.fragment(info, conv.npc, ev, out);
        conv.step += 1;
        conv.line = Some((info, topic));
        out.push(Out::Line { conv: conv.id, step: conv.step, npc: conv.npc, topic, info });
    }

    /// After a line: the conversation ends (Goodbye) or the talker gets the next menu (the line's choices, else the
    /// top-level topics); an empty menu ends it too.
    ///
    /// A line already said is never taken back (its fragment has run): this cannot fail. A next menu that cannot be decided
    /// ends the conversation (the line's End, `End` to every game), reported (`Out::Dropped`).
    fn next(&mut self, cx: &Ctx, conv: Conv, rolls: &mut Rolls, out: &mut Vec<Out>) {
        self.next_at(cx, conv, rolls, out, 0)
    }

    fn next_at(&mut self, cx: &Ctx, mut conv: Conv, rolls: &mut Rolls, out: &mut Vec<Out>, depth: u32) {
        let (info, _) = conv.line.expect("a line was said");
        match dialogue::after_line(cx.d, info, conv.root_goodbye) {
            After::End => return self.finish(cx, conv, out),
            After::Continue | After::Choose => {}
        }
        let menu = dialogue::choices(cx.d, info, 0, conv.npc, conv.who.player_ref, cx.env, &mut self.st, rolls).and_then(|m| {
            if m.is_empty() {
                dialogue::menu(cx.d, cx.teller, conv.npc, conv.who.player_ref, cx.env, &mut self.st, rolls)
            } else {
                Ok(m)
            }
        });
        self.drained(out);
        let menu = match menu {
            Ok(m) => m,
            Err(u) => {
                out.push(Out::Dropped { func: u.func, form: u.form });
                return self.finish(cx, conv, out);
            }
        };
        if menu.is_empty() {
            return self.finish(cx, conv, out);
        }
        if dialogue::after_line(cx.d, info, conv.root_goodbye) == After::Continue {
            // Invisible Continue: the first entry is said at once
            let it = menu[0];
            if depth >= MAX_CONTINUE {
                return self.finish(cx, conv, out);
            }
            self.say(cx, &mut conv, it.topic, it.info, out);
            return self.next_at(cx, conv, rolls, out, depth + 1);
        }
        conv.menu = menu.clone();
        out.push(Out::Menu { to: conv.who.conn, conv: conv.id, step: conv.step, items: menu });
        self.convs.insert(conv.npc, conv);
    }

    fn finish(&mut self, cx: &Ctx, mut conv: Conv, out: &mut Vec<Out>) {
        if let Some((prev, _)) = conv.line.take() {
            dialogue::said(cx.d, &mut self.st, prev, TopicInfoEvent::End, &cx.now);
            cx.fragment(prev, conv.npc, TopicInfoEvent::End, out);
        }
        self.convs.remove(&conv.npc);
        out.push(Out::End { conv: conv.id, npc: conv.npc });
    }

    /// (mq-run round 137) An NPC's idle Hello to a player near it (SE 38601 decided it: `dialogue::GreetClock`): the Story Manager's
    /// Hello (`story_pick` (7, 79), docs/re/AI.md 14.3 step 3), said to no one in particular. `story` scopes it: a picked info it
    /// refuses (ambient chatter, no fragment) is not said here and the dialogue state is left as it was (`Hello::Ambient`: the engine
    /// said something, the caller restarts the greeting clock; each game's engine says such a line itself). A story Hello is a
    /// conversation of one line held by no player (holder 0: every game has the NPC say it), its Begin and End events at once,
    /// then its end. Nothing while the NPC is in a conversation.
    pub fn hello(&mut self, cx: &Ctx, npc: RefId, player: RefId, rolls: &mut Rolls, story: &dyn Fn(FormId) -> bool) -> Result<(Hello, Vec<Out>), Unsupported> {
        let mut out = Vec::new();
        if self.convs.contains_key(&npc) {
            return Ok((Hello::Nothing, out));
        }
        let before = self.st.clone();
        let pick = match dialogue::story_pick(cx.d, cx.teller, 7, dialogue::SUB_HELLO, npc, player, cx.env, &mut self.st, rolls) {
            Ok(p) => p,
            Err(u) => {
                self.st = before;
                return Err(u);
            }
        };
        let Some(info) = pick.filter(|&i| story(i)) else {
            self.st = before;
            return Ok((pick.map_or(Hello::Nothing, Hello::Ambient), out));
        };
        self.drained(&mut out);
        self.next = self.next.wrapping_add(1).max(1);
        let who = Who { pid: String::new(), conn: 0, player_ref: player };
        let mut conv = Conv { id: self.next, npc, who, step: 0, root_goodbye: false, line: None, menu: Vec::new() };
        out.push(Out::Talking { npc, conv: conv.id, holder: 0 });
        let topic = cx.d.infos.get(&info).map_or(0, |i| i.topic);
        self.say(cx, &mut conv, topic, info, &mut out);
        self.finish(cx, conv, &mut out);
        Ok((Hello::Story(info), out))
    }

    /// (r899) A bark: the Story Manager's (category, subtype) line for `npc` (SE 38350 / SE 43467: `story_pick`, docs/re/AI.md 14.11),
    /// `player` the target its conditions read. Said at once to every game (no conversation is held: a bark is not one), its Begin
    /// and End events at once (the info's said byte and reset hours, SE 25075) and its fragments run (`Out::Fragment`). None: no info
    /// passes (nothing said, the state as it was). Nothing while the NPC is in a conversation.
    pub fn bark(&mut self, cx: &Ctx, npc: RefId, category: u8, subtype: u16, player: RefId, rolls: &mut Rolls) -> Result<(Option<(FormId, FormId)>, Vec<Out>), Unsupported> {
        let mut out = Vec::new();
        if self.convs.contains_key(&npc) {
            return Ok((None, out));
        }
        let before = self.st.clone();
        let pick = match dialogue::story_pick(cx.d, cx.teller, category, subtype, npc, player, cx.env, &mut self.st, rolls) {
            Ok(p) => p,
            Err(u) => {
                self.st = before;
                return Err(u);
            }
        };
        let Some(info) = pick else {
            self.st = before;
            return Ok((None, out));
        };
        self.drained(&mut out);
        let topic = cx.d.infos.get(&info).map_or(0, |i| i.topic);
        let ev = dialogue::set_root(cx.d, &mut self.st, info, &cx.now);
        cx.fragment(info, npc, ev, &mut out);
        dialogue::said(cx.d, &mut self.st, info, TopicInfoEvent::End, &cx.now);
        cx.fragment(info, npc, TopicInfoEvent::End, &mut out);
        Ok((Some((topic, info)), out))
    }

    /// A player talks to `npc`.
    pub fn talk(&mut self, cx: &Ctx, who: &Who, seq: u32, npc: RefId, rolls: &mut Rolls) -> Result<Vec<Out>, Unsupported> {
        if let Some(r) = self.repeat(who, seq) {
            return Ok(r);
        }
        let mut out = Vec::new();
        if let Some(c) = self.convs.get_mut(&npc) {
            if c.who.pid != who.pid {
                out.push(Out::Busy { to: who.conn, seq, npc, holder: c.who.conn });
            } else {
                // the holder again (a reconnect): where the conversation stands, nothing re-run
                c.who.conn = who.conn;
                out.push(Out::Talking { npc, conv: c.id, holder: who.conn });
                if let Some((info, topic)) = c.line {
                    out.push(Out::Line { conv: c.id, step: c.step, npc, topic, info });
                }
                out.push(Out::Menu { to: who.conn, conv: c.id, step: c.step, items: c.menu.clone() });
            }
            self.remember(who, seq, &out);
            return Ok(out);
        }
        self.next = self.next.wrapping_add(1).max(1);
        let mut conv = Conv { id: self.next, npc, who: who.clone(), step: 0, root_goodbye: false, line: None, menu: Vec::new() };
        // decided before anything is said or changed: an unknown here (none is expected: the greeting drops what it cannot
        // decide) refuses the Talk with nothing run
        let greeting = match dialogue::greeting(cx.d, cx.teller, None, npc, who.player_ref, cx.env, &mut self.st, rolls) {
            Ok(g) => g,
            Err(u) => {
                self.st.take_dropped();
                self.next -= 1;
                return Err(u);
            }
        };
        out.push(Out::Talking { npc, conv: conv.id, holder: who.conn });
        // (r621) granted: the actor has talked to the player (its form flag 0x40, GetTalkedToPC), set after the greeting was decided so
        // a first meeting's greeting still reads it unset
        self.st.talked.insert(npc);
        self.drained(&mut out);
        match greeting {
            Some(g) if dialogue::greets_without_menu(cx.d, g) => {
                // TESNPC::Activate: said, no menu, no conversation held
                let topic = cx.d.infos.get(&g).map_or(0, |i| i.topic);
                self.say(cx, &mut conv, topic, g, &mut out);
                self.finish(cx, conv, &mut out);
            }
            Some(g) => {
                let topic = cx.d.infos.get(&g).map_or(0, |i| i.topic);
                conv.root_goodbye = cx.d.infos.get(&g).is_some_and(|i| i.flags & dialogue::info_flag::GOODBYE != 0);
                self.say(cx, &mut conv, topic, g, &mut out);
                self.next(cx, conv, rolls, &mut out);
            }
            None => {
                // no greeting: the menu opens on the top-level topics
                let menu = dialogue::menu(cx.d, cx.teller, npc, who.player_ref, cx.env, &mut self.st, rolls);
                self.drained(&mut out);
                let menu = match menu {
                    Ok(m) => m,
                    Err(u) => {
                        out.push(Out::Dropped { func: u.func, form: u.form });
                        Vec::new()
                    }
                };
                if menu.is_empty() {
                    self.finish(cx, conv, &mut out);
                } else {
                    conv.menu = menu.clone();
                    out.push(Out::Menu { to: who.conn, conv: conv.id, step: 0, items: menu });
                    self.convs.insert(npc, conv);
                }
            }
        }
        self.remember(who, seq, &out);
        Ok(out)
    }

    fn conv_of(&self, who: &Who, conv: u32) -> Option<RefId> {
        self.convs.values().find(|c| c.id == conv && c.who.pid == who.pid).map(|c| c.npc)
    }

    /// The talker chooses `topic` from its menu.
    pub fn choose(&mut self, cx: &Ctx, who: &Who, seq: u32, conv: u32, topic: FormId, rolls: &mut Rolls) -> Result<Vec<Out>, Unsupported> {
        if let Some(r) = self.repeat(who, seq) {
            return Ok(r);
        }
        let mut out = Vec::new();
        let Some(npc) = self.conv_of(who, conv) else {
            out.push(Out::Refused { to: who.conn, seq, why: "conversation" });
            self.remember(who, seq, &out);
            return Ok(out);
        };
        let mut c = self.convs.remove(&npc).unwrap();
        c.who.conn = who.conn;
        let Some(item) = c.menu.iter().find(|m| m.topic == topic).copied() else {
            out.push(Out::Refused { to: who.conn, seq, why: "topic" });
            self.convs.insert(npc, c);
            self.remember(who, seq, &out);
            return Ok(out);
        };
        c.menu.clear();
        self.say(cx, &mut c, item.topic, item.info, &mut out);
        self.next(cx, c, rolls, &mut out);
        self.remember(who, seq, &out);
        Ok(out)
    }

    /// The talker leaves the conversation (Goodbye from the menu, walked away).
    pub fn bye(&mut self, cx: &Ctx, who: &Who, seq: u32, conv: u32) -> Vec<Out> {
        if let Some(r) = self.repeat(who, seq) {
            return r;
        }
        let mut out = Vec::new();
        match self.conv_of(who, conv) {
            Some(npc) => {
                let c = self.convs.remove(&npc).unwrap();
                self.finish(cx, c, &mut out);
            }
            None => out.push(Out::Refused { to: who.conn, seq, why: "conversation" }),
        }
        self.remember(who, seq, &out);
        out
    }

    /// The player is gone for good (left, or its reconnect grace ran out): its conversations end.
    pub fn gone(&mut self, cx: &Ctx, pid: &str) -> Vec<Out> {
        let mine: Vec<RefId> = self.convs.values().filter(|c| c.who.pid == pid).map(|c| c.npc).collect();
        let mut out = Vec::new();
        for npc in mine {
            let c = self.convs.remove(&npc).unwrap();
            self.finish(cx, c, &mut out);
        }
        out
    }

    /// The state every game needs on joining: who is talking to whom.
    pub fn snapshot(&self) -> Vec<Out> {
        self.convs.values().map(|c| Out::Talking { npc: c.npc, conv: c.id, holder: c.who.conn }).collect()
    }
}
