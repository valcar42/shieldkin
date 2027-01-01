//! (r871) The server AI's presentation channel, the server's half (docs/design/visible-effects.md; sk-sim present.rs is the
//! vocabulary): each `Show` the regions' runners and the fights make goes to every joined game in its space as ONE engine command,
//! `ShieldKin.Show` (kEngineCmd on the RELIABLE channel, ordered with the story's commands), which the client's Quests.cpp `Run`
//! carries out on the puppet ([Experimental] AiShows). A show is an event with an expiry (delivery.md): a game drops one that comes
//! later than `SHOW_TTL_S` after it was made or whose actor is not loaded; it is never held and never replayed to a late joiner
//! (what lasts, a seat, a lock, a door, is a fact already).
//!
//! The command's arguments: 0 kind (Int: 1 anim, 2 attack, 3 launch, 4 place, 5 sound, 6 say), 1 the server's time it was made (Float, s),
//! 2 the TTL (Float, s), then by kind: anim: 3 event (Str); attack: 3 target (Form), 4 release (Bool); launch: 3 target (Form),
//! 4..6 from, 7..9 dir, 10 speed (0: the ammo's own), 11 hand (Int: 255 the ammo, else the casting hand), (r891) 12 the spell cast
//! (Form: the bolt a game draws is that spell's projectile; (r996) for an arrow the AMMO the server's loadout shoots, 0 when it names none:
//! a game then draws what its copy has equipped); (r996) attack, a draw only: 5 the bow the server has in its hand (Form; not sent when
//! none is named); place: 3 base (Form),
//! 4..6 at, 7 yaw; sound: 3 form (Form), 4..6 at;
//! (r899) say (6): 3 topic (Form), 4 info (Form). The command's target is the actor (0 for a point).
//! (r921) look (7; the number assigned by the coordinator's number registry, 2026-12-21): where the server's NPC looks, and the body
//! heading it was turned to (looks.rs `look`, below): 3 what (Int: 0 nothing, 1 an actor, 2 a point), 4 why (Int: the engine's
//! head-track slot: 0 default, 3 combat, 4 dialogue), 5 the target (Int: the `target` fact's number: PLAYER_TARGET | player id for a
//! player's body, an NPC's form, 0), 6..8 the point, 9 turn (Bool: the body is turned to it), 10 the heading (Float, rad; the NPC
//! batch carries the same). Unlike the kinds above a look is STATE, not a moment: its TTL (arg 2, looks.rs TTL_S) is how long a game
//! keeps the word without hearing it again, the server sends a standing word again every looks.rs REFRESH_S, a game keeps it for an
//! NPC that is not loaded yet, and "nothing" is sent to clear.
use crate::net::CmdArg;
use sk_sim::present::Show;

/// How long a show stays worth playing (s): a game that gets it later drops it.
pub const SHOW_TTL_S: f32 = 2.0;
/// The command's native.
pub const NATIVE: &str = "ShieldKin.Show";

fn switch(name: &str) -> bool {
    std::env::var(name).map_or(true, |v| v != "0")
}

/// (r871) SK_AI_SHOWS=0: the channel is off (no show is sent; the AI's visible effects are silent, as before r871).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_AI_SHOWS"))
}

/// (r871) SK_USEWEAPON_SHOW=0: a region's UseWeapon (its runner's shows) is not shown.
pub fn use_weapon_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_USEWEAPON_SHOW"))
}

/// (r891) SK_IDLE_SHOW=0: a region's UseIdleMarker idles (its runner's `Anim` shows) are not shown (the idles still run on the server).
pub fn idle_shows_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_IDLE_SHOW"))
}

/// (r891) Whether a region runner's show goes out: an idle (`Anim`) by SK_IDLE_SHOW, the rest (UseWeapon's) by SK_USEWEAPON_SHOW.
pub fn runner_show_on(s: &Show) -> bool {
    match s {
        Show::Anim { .. } => idle_shows_on(),
        _ => use_weapon_on(),
    }
}

/// (r871) SK_FIGHT_MISSILE_SHOW=0: a fight's arrows and bolts are not shown.
pub fn fight_missiles_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_FIGHT_MISSILE_SHOW"))
}

/// (r891) SK_FIGHT_CAST_SHOW=0: a fight's casts are not animated (their start, BeginCastRight / Left, and their release; the bolt is
/// SK_FIGHT_MISSILE_SHOW's).
pub fn fight_casts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_FIGHT_CAST_SHOW"))
}

/// (r871) SK_EXT_ACTIVATE=0: a streamed exterior region's Activate procedures reach nobody (as before r871).
pub fn ext_activate_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_EXT_ACTIVATE"))
}

/// (r996, 12-24) SK_SHOW_AMMO=0: an arrow's launch names no ammo (arg 12 is 0, as before r996): a game draws what its copy has equipped,
/// and a puppet, whose own AI never equips its arrows, has none.
pub fn ammo_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_SHOW_AMMO"))
}

/// (r996, 12-24) SK_SHOW_BOW=0: an archer's draw does not name the bow the server has in its hand (as before r996).
pub fn bow_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_SHOW_BOW"))
}

/// (r996, 12-24) SK_FIGHT_DRAW_SHOW=0: a fight's bow draw is not told (as before r996: the stream's attacking bit played it as a melee swing).
pub fn fight_draws_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("SK_FIGHT_DRAW_SHOW"))
}

/// (r996) What an archer shoots with, from the loadout the server gave it (sk-sim loadout.rs): the bow in its hand and the ammo its damage is
/// of. 0: none (no bow in hand; or a record with no ammo of its own: the engine then has no shot to choose, and none is invented).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arms {
    pub bow: u32,
    pub ammo: u32,
}

impl Arms {
    pub fn of(l: &sk_sim::combat::loadout::Loadout) -> Arms {
        if l.stats.weapon.class == sk_sim::combat::Class::Bow { Arms { bow: l.weapon, ammo: l.ammo } } else { Arms::default() }
    }

    /// As the switches let it out (`ammo`: SK_SHOW_AMMO, `bow`: SK_SHOW_BOW).
    pub fn told(self, ammo: bool, bow: bool) -> Arms {
        Arms { bow: if bow { self.bow } else { 0 }, ammo: if ammo { self.ammo } else { 0 } }
    }
}

/// (r996) Whether show `s` is one an archer's `Arms` belong to: a draw, or an arrow's launch.
pub fn wants_arms(s: &Show) -> bool {
    matches!(s, Show::Attack { release: false, .. } | Show::Launch { hand: sk_sim::combat::ARROW, .. })
}

/// The kind number of show `s` (the command's argument 0).
pub fn kind(s: &Show) -> i32 {
    match s {
        Show::Anim { .. } => 1,
        Show::Attack { .. } => 2,
        Show::Launch { .. } => 3,
        Show::Place { .. } => 4,
        Show::Sound { .. } => 5,
        Show::Say { .. } => 6,
    }
}

/// (r996) Which shows the server's log names beyond the process's first ones: the first `FIRST` of each (kind, actor), again after `QUIET_S`
/// without one, so a later scene of the same launch still has its lines (the client's ShowRules.h `ShownLog`, the same rule). Bounded.
#[derive(Default)]
pub struct ShownLog {
    pairs: std::collections::BTreeMap<(i32, u32), (u8, f64)>,
}

impl ShownLog {
    const FIRST: u8 = 3;
    const QUIET_S: f64 = 30.0;
    const PAIRS: usize = 256;

    pub fn says(&mut self, kind: i32, actor: u32, now: f64) -> bool {
        let k = (kind, actor);
        if !self.pairs.contains_key(&k) && self.pairs.len() >= Self::PAIRS {
            self.pairs.retain(|_, p| now - p.1 < Self::QUIET_S);
            if self.pairs.len() >= Self::PAIRS {
                return false;
            }
        }
        let p = self.pairs.entry(k).or_insert((0, now));
        if now - p.1 >= Self::QUIET_S {
            p.0 = 0;
        }
        p.1 = now;
        let says = p.0 < Self::FIRST;
        p.0 = p.0.saturating_add(1).min(Self::FIRST);
        says
    }
}

fn form(f: u32) -> CmdArg {
    CmdArg::Form(f, if f == 0 { String::new() } else { "Actor".into() })
}

fn v3(v: sk_sim::state::Vec3, a: &mut Vec<CmdArg>) {
    a.extend([CmdArg::Float(v.x), CmdArg::Float(v.y), CmdArg::Float(v.z)]);
}

/// The engine command of show `s` made at server time `now`: (native, target, args). `arms`: what its archer shoots with (`Arms::told`).
pub fn command(s: &Show, arms: Arms, now: f64) -> (&'static str, u32, Vec<CmdArg>) {
    let head = |k: i32| vec![CmdArg::Int(k), CmdArg::Float(now as f32), CmdArg::Float(SHOW_TTL_S)];
    let args = match s {
        Show::Anim { event, .. } => {
            let mut a = head(1);
            a.push(CmdArg::Str(event.clone()));
            a
        }
        Show::Attack { target, release, .. } => {
            let mut a = head(2);
            a.extend([form(*target), CmdArg::Bool(*release)]);
            if !*release && arms.bow != 0 {
                a.push(CmdArg::Form(arms.bow, "Weapon".into()));
            }
            a
        }
        Show::Launch { target, from, dir, speed, hand, item, .. } => {
            let mut a = head(3);
            a.push(form(*target));
            v3(*from, &mut a);
            v3(*dir, &mut a);
            let (item, kind) = if *hand == sk_sim::combat::ARROW { (arms.ammo, "Ammo") } else { (*item, "Spell") };
            a.extend([CmdArg::Float(*speed), CmdArg::Int(*hand as i32), CmdArg::Form(item, if item == 0 { String::new() } else { kind.into() })]);
            a
        }
        Show::Place { base, at, yaw } => {
            let mut a = head(4);
            a.push(CmdArg::Form(*base, "Form".into()));
            v3(*at, &mut a);
            a.push(CmdArg::Float(*yaw));
            a
        }
        Show::Sound { form: f, at } => {
            let mut a = head(5);
            a.push(CmdArg::Form(*f, "Form".into()));
            v3(*at, &mut a);
            a
        }
        Show::Say { topic, info, .. } => {
            let mut a = head(6);
            a.extend([CmdArg::Form(*topic, "Form".into()), CmdArg::Form(*info, "Form".into())]);
            a
        }
    };
    (NATIVE, s.actor(), args)
}

/// (r921) The look word of `npc` made at server time `now`: kind 7 (the header's arguments).
pub fn look(npc: u32, l: &crate::looks::Look, now: f64) -> (&'static str, u32, Vec<CmdArg>) {
    use crate::looks::Target;
    let (what, point) = match l.target {
        Target::Nothing => (0, [0.0; 3]),
        Target::Player(_) | Target::Npc(_) => (1, [0.0; 3]),
        Target::Point(p) => (2, p),
    };
    let args = vec![
        CmdArg::Int(7),
        CmdArg::Float(now as f32),
        CmdArg::Float(crate::looks::TTL_S),
        CmdArg::Int(what),
        CmdArg::Int(l.why as i32),
        CmdArg::Int(crate::looks::target_value(l.target) as i32),
        CmdArg::Float(point[0]),
        CmdArg::Float(point[1]),
        CmdArg::Float(point[2]),
        CmdArg::Bool(l.turn.is_some()),
        CmdArg::Float(l.turn.unwrap_or(0.0)),
    ];
    (NATIVE, npc, args)
}

/// A one-line log of a look word.
pub fn describe_look(npc: u32, l: &crate::looks::Look) -> String {
    use crate::looks::Target;
    let at = match l.target {
        Target::Nothing => "nothing".to_string(),
        Target::Player(id) => format!("player {id}"),
        Target::Npc(f) => format!("{f:08X}"),
        Target::Point(p) => format!("({:.0},{:.0},{:.0})", p[0], p[1], p[2]),
    };
    format!("{npc:08X} looks at {at} ({:?}){}", l.why, l.turn.map_or(String::new(), |y| format!(", body turned to {:.0} deg", y.to_degrees())))
}

/// A one-line log of a show (the server's log names every show it sends, once), with what its archer shoots with.
pub fn describe(s: &Show, arms: Arms) -> String {
    let named = match s {
        Show::Attack { release: false, .. } if arms.bow != 0 => format!(" with {:08X}", arms.bow),
        Show::Launch { hand: sk_sim::combat::ARROW, .. } if arms.ammo != 0 => format!(" ammo {:08X}", arms.ammo),
        Show::Launch { hand: sk_sim::combat::ARROW, .. } => " (no ammo named)".to_string(),
        _ => String::new(),
    };
    let line = match s {
        Show::Anim { actor, event } => format!("{actor:08X} anim {event}"),
        Show::Attack { actor, target, release } => format!("{actor:08X} {} at {target:08X}", if *release { "looses" } else { "draws" }),
        Show::Launch { by, target, from, dir, hand, item, .. } => {
            format!("{by:08X} launches {} at {target:08X} from ({:.0},{:.0},{:.0}) dir ({:.2},{:.2},{:.2})", if *hand == sk_sim::combat::ARROW { "an arrow".to_string() } else { format!("spell {item:08X} (hand {hand})") }, from.x, from.y, from.z, dir.x, dir.y, dir.z)
        }
        Show::Place { base, .. } => format!("place {base:08X}"),
        Show::Sound { form, .. } => format!("sound {form:08X}"),
        Show::Say { actor, topic, info } => format!("{actor:08X} says {info:08X} (topic {topic:08X})"),
    };
    line + &named
}

#[cfg(test)]
mod tests {
    use super::*;
    use sk_sim::state::Vec3;

    #[test]
    fn r871_a_launch_is_one_show_command_with_its_line() {
        let s = Show::Launch { by: 0xD56D7, target: 0x14, from: Vec3::new(1.0, 2.0, 100.0), dir: Vec3::new(0.0, 1.0, 0.0), speed: 0.0, hand: sk_sim::combat::ARROW, item: 0 };
        let (n, t, a) = command(&s, Arms::default(), 12.5);
        assert_eq!((n, t), (NATIVE, 0xD56D7));
        assert_eq!(a.len(), 13);
        assert!(matches!(a[0], CmdArg::Int(3)) && matches!(a[1], CmdArg::Float(x) if x == 12.5) && matches!(a[2], CmdArg::Float(x) if x == SHOW_TTL_S));
        assert!(matches!(a[3], CmdArg::Form(0x14, _)) && matches!(a[6], CmdArg::Float(z) if z == 100.0) && matches!(a[8], CmdArg::Float(y) if y == 1.0));
        assert!(matches!(a[11], CmdArg::Int(255)) && matches!(a[12], CmdArg::Form(0, _)));
        // (r891) a spell's bolt names the spell (arg 12)
        let (_, _, a) = command(&Show::Launch { by: 7, target: 8, from: Vec3::ZERO, dir: Vec3::new(0.0, 1.0, 0.0), speed: 2000.0, hand: 0, item: 0x12FCD }, Arms { bow: 1, ammo: 2 }, 1.0);
        assert!(matches!(a[11], CmdArg::Int(0)) && matches!(&a[12], CmdArg::Form(0x12FCD, k) if k == "Spell"));
        // the wire takes it (kEngineCmd)
        assert!(!crate::net::engine_cmd(1, 0, n, t, -1, &a).is_empty());
    }

    #[test]
    fn r871_attack_and_anim_args() {
        let (_, t, a) = command(&Show::Attack { actor: 7, target: 8, release: true }, Arms::default(), 1.0);
        assert_eq!(t, 7);
        assert!(matches!(a[0], CmdArg::Int(2)) && matches!(a[3], CmdArg::Form(8, _)) && matches!(a[4], CmdArg::Bool(true)));
        let (_, _, a) = command(&Show::Anim { actor: 7, event: "bowAttackStart".into() }, Arms::default(), 1.0);
        assert!(matches!(&a[3], CmdArg::Str(e) if e == "bowAttackStart"));
    }

    /// (r996) The log names a later scene's archer whatever came before, and a long fight only at its start; its memory is bounded.
    #[test]
    fn r996_the_log_names_each_actors_first_shows() {
        let mut l = ShownLog::default();
        assert_eq!((0..90).filter(|i| l.says(1, 0xFE00_E795, *i as f64 * 0.1)).count(), 3);
        assert_eq!([9.0, 11.0, 13.0, 15.0, 45.0].map(|t| l.says(3, 0xFE00_E796, t)), [true, true, true, false, true]);
        assert_eq!((0..10_000).filter(|&a| l.says(2, a, 50.0)).count(), ShownLog::PAIRS - 1, "full: no more pairs (the archer's, just seen, stays)");
        assert!(l.says(2, 77_777, 100.0) && l.pairs.len() == 1);
    }

    /// (r996) An arrow's launch names the ammo (arg 12), a draw the bow (arg 5); each switch off, the old command to the byte.
    #[test]
    fn r996_a_launch_names_the_ammo_and_a_draw_the_bow() {
        let arms = Arms { bow: 0x13985, ammo: 0x1397D };
        let arrow = Show::Launch { by: 7, target: 0x14, from: Vec3::ZERO, dir: Vec3::new(0.0, 1.0, 0.0), speed: 3600.0, hand: sk_sim::combat::ARROW, item: 0 };
        let draw = Show::Attack { actor: 7, target: 0x14, release: false };
        let loose = Show::Attack { actor: 7, target: 0x14, release: true };
        let wire = |s: &Show, a: Arms| {
            let (n, t, args) = command(s, a, 1.0);
            crate::net::engine_cmd(1, 0, n, t, -1, &args)
        };
        let (_, _, a) = command(&arrow, arms.told(true, true), 1.0);
        assert!(a.len() == 13 && matches!(a[11], CmdArg::Int(255)) && matches!(&a[12], CmdArg::Form(0x1397D, k) if k == "Ammo"));
        let (_, _, a) = command(&draw, arms.told(true, true), 1.0);
        assert!(a.len() == 6 && matches!(&a[5], CmdArg::Form(0x13985, k) if k == "Weapon"));
        // off (SK_SHOW_AMMO=0, SK_SHOW_BOW=0): no name; the loose never has one
        let (_, _, a) = command(&arrow, arms.told(false, true), 1.0);
        assert!(a.len() == 13 && matches!(&a[12], CmdArg::Form(0, k) if k.is_empty()));
        assert_eq!(command(&draw, arms.told(true, false), 1.0).2.len(), 5);
        assert_eq!(wire(&loose, arms), wire(&loose, Arms::default()));
        assert!(wants_arms(&arrow) && wants_arms(&draw) && !wants_arms(&loose));
        // the server's log: the lines the scene asks for still start them
        assert!(describe(&arrow, arms).starts_with("00000007 launches an arrow at 00000014 from") && describe(&arrow, arms).ends_with(" ammo 0001397D"));
        assert!(describe(&arrow, Arms::default()).ends_with("(no ammo named)"));
        assert_eq!(describe(&draw, arms), "00000007 draws at 00000014 with 00013985");
        // a spell's launch (a mage's, a dragon's breath, a staff's) names its spell whatever the arms
        assert!(!wants_arms(&Show::Launch { by: 7, target: 8, from: Vec3::ZERO, dir: Vec3::ZERO, speed: 1.0, hand: 0, item: 5 }));
    }

    /// (r921) kind 7: the same word for every game: the talker as PLAYER_TARGET | id, the heading, the TTL; "nothing" is a word too.
    #[test]
    fn r921_a_look_is_kind_7_with_its_target_and_heading() {
        use crate::looks::{Look, Target, Why, NOTHING, TTL_S};
        let (n, t, a) = look(0x1347A, &Look { target: Target::Player(2), why: Why::Dialogue, turn: Some(1.5) }, 9.0);
        assert_eq!((n, t, a.len()), (NATIVE, 0x1347A, 11));
        assert!(matches!(a[0], CmdArg::Int(7)) && matches!(a[1], CmdArg::Float(x) if x == 9.0) && matches!(a[2], CmdArg::Float(x) if x == TTL_S));
        assert!(matches!(a[3], CmdArg::Int(1)) && matches!(a[4], CmdArg::Int(4)) && matches!(a[5], CmdArg::Int(0x7F00_0002)));
        assert!(matches!(a[9], CmdArg::Bool(true)) && matches!(a[10], CmdArg::Float(y) if y == 1.5));
        let (_, _, a) = look(0x1347A, &NOTHING, 9.0);
        assert!(matches!(a[3], CmdArg::Int(0)) && matches!(a[5], CmdArg::Int(0)) && matches!(a[9], CmdArg::Bool(false)));
        let (_, _, a) = look(7, &Look { target: Target::Point([1.0, 2.0, 3.0]), why: Why::Default, turn: None }, 1.0);
        assert!(matches!(a[3], CmdArg::Int(2)) && matches!(a[8], CmdArg::Float(z) if z == 3.0));
        assert!(!crate::net::engine_cmd(1, 0, n, 7, -1, &a).is_empty());
        assert_eq!(describe_look(0x1347A, &Look { target: Target::Player(2), why: Why::Dialogue, turn: None }), "0001347A looks at player 2 (Dialogue)");
    }

    /// The guard's server half: a region's outputs that a consumer drops with a wildcard must still name `Out::Show`, so a show is never
    /// swallowed by a `_ => {}` (interiors.rs, streamnpcs.rs map the regions' outputs to the fights' outputs).
    #[test]
    fn r871_present_guard_regions_forward_shows() {
        for (name, src) in [("interiors.rs", include_str!("interiors.rs")), ("streamnpcs.rs", include_str!("streamnpcs.rs"))] {
            let maps = src.matches("Out::Batch(bytes) => outs.push(").count();
            let shows = src.matches("Out::Show(s) => outs.push(").count();
            assert!(maps >= 1, "{name}: the region's output map was found");
            assert_eq!(maps, shows, "{name}: every map of a region's outputs forwards its shows (r871)");
        }
    }
}
