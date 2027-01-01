//! (r1027) Who joins a fight of the server's is the server's rule, the engine's own (docs/re/AI.md 19.2, 19.3, 19.7).
//!
//! Before r1027 an NPC came into a server fight beside the party only when a game's engine said it was in combat (fights.rs
//! `on_owner_combat` -> `take_ally`). No game runs a character any more, so nobody ever did: build 463's hosted stall-mq104-70-kill had the
//! Western Watchtower's four patrol guards (000D8C55..58) greeting the party beside the dragon it fought.
//!
//! **The rule.** A character the server runs, in no fight, standing where a player loads the place (AI.md 22), looks at those fighting in
//! its space, nearest first. It notices one as the server's other detections do (serverfoes.rs): within detection's distance (AI.md 11.1;
//! a flyer in the air x fSneakFlyingDistanceMult) and in its line of sight. Then, of 19.7's "interesting actor" tests, the two that are
//! about a fight:
//! 1. **a hostile on sight it does not already fight** (0x140680300, the table of 19.3 on its Aggression): it goes for that foe. The
//!    watchtower's guards: their faction 0001C9FC has the DragonFaction 00032D9C as an enemy, Aggression 1.
//! 2. **a combatant it should help** (0x1406806E0, 0x1405F0290; `CombatManager` 0x1407D16C0): it should help B (its Assistance: 1 an ally,
//!    2 a friend too; never a frenzied B; a wanted B only at Morality 0), should help none of B's group's targets, and is hostile on sight
//!    to none of B's group. It joins on B's side, whichever that is.
//!
//! **Sides.** The server's fights have two: the party with its allies, and the foes. One hostile to the players by the same table never
//! comes in on the party's side (serverfoes.rs starts its own fight on them). One that helps a crime's guard goes for the thief alone, as
//! that guard does.
//!
//! **Conservative readings, not decompiled** (AI.md 19.9): which call turns an "interesting actor" into StartCombat, so nothing is read
//! from the package or the distance beyond detection; the detection score (11.2: light, sound, the view cone), as in serverfoes.rs. Aggro
//! radii start no joining here (19.11: a wolf on a guard). An NPC hostile to a guard but not to the players is on neither side: it does not
//! join. No teammate branch: the server keeps no teammate (SetPlayerTeammate is routed to the games, natives.rs), so a follower joins by
//! its own reactions like anyone.
//!
//! **Who is never asked** (the caller): one on a playing scene's package or held or walked by it, one the story restrained (AI.md 26-28),
//! the dead and the disabled.
use crate::createdfoes::Standing;
use crate::fights::{Data, Fights, Live, NO_PLAYER, NPC_FIGHT_CAP};
use sk_sim::ai::assault::{joins_fight, should_help, Help};
use std::collections::BTreeSet;

/// (r1027, 12-25) default on; `0`: nobody joins a server fight by the server's rule (as before: a game's combat report, which none sends).
pub fn on() -> bool {
    std::env::var("SK_FIGHT_JOINS").map_or(true, |v| v != "0")
}

/// Seconds between two passes: the detection's refresh at the second highest priority (AI.md 11.4: 4 = 0.5 s).
pub const EVERY: f64 = 0.5;

/// One fighter of the server's (fights.rs `fighters`).
#[derive(Clone, Debug)]
pub struct Fighter {
    pub form: u32,
    /// its record, and the server's roll for a placed leveled actor
    pub base: u32,
    pub pick: Option<u32>,
    pub pos: [f32; 3],
    /// from how far it is detected (a dragon in the air: further)
    pub reach: f32,
    /// on the party's side
    pub ally: bool,
    /// a crime's response: its thieves (NO_PLAYER: a foe that fights no player yet)
    pub only: BTreeSet<u16>,
    /// the players in its fight
    pub group: Vec<u16>,
    /// the NPC it fights now
    pub on: Option<u32>,
}

impl Fighter {
    fn on_thieves(&self) -> bool {
        self.only.iter().any(|&p| p != NO_PLAYER)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// the party's, against `foe`
    Party { foe: u32 },
    /// the side of the foe `beside`, on `player` first; `only`: that foe's (a crime's thieves)
    Foe { beside: u32, player: Option<u16>, only: BTreeSet<u16> },
}

#[derive(Clone, Debug)]
pub struct Join {
    pub who: Standing,
    pub side: Side,
    pub why: String,
}

/// One of a fight: a player or an NPC.
#[derive(Clone, Copy, PartialEq)]
enum One<'a> {
    Player(u16),
    Npc(&'a Fighter),
}

impl PartialEq for Fighter {
    fn eq(&self, o: &Fighter) -> bool {
        self.form == o.form
    }
}

struct Asker<'a> {
    data: &'a Data,
    who: (u32, Option<u32>, &'a Live),
    live: &'a dyn Fn(u32) -> Live,
    /// (player) wanted: guards after it, or it is the enemy of this one's crime faction (0x1405DFE80)
    wanted: &'a dyn Fn(u16) -> bool,
}

impl Asker<'_> {
    /// 19.3, mode -1: would it attack `b` on sight?
    fn hostile(&self, b: One) -> bool {
        match b {
            One::Player(_) => self.data.starts_on_sight(self.who.0, self.who.1, self.who.2),
            One::Npc(b) => self.data.npc_view(self.who, (b.base, b.pick, &(self.live)(b.form))).is_some_and(|(ai, r)| Data::on_sight_npc(ai.aggression as i32, r)),
        }
    }

    /// 19.7: should it help `b`?
    fn helps(&self, b: One) -> bool {
        let (view, b_aggression, b_wanted, b_is_player) = match b {
            One::Player(p) => (self.data.player_view(self.who), 0, (self.wanted)(p), true),
            One::Npc(b) => {
                let theirs = (self.live)(b.form);
                let me = self.data.npc_view((b.base, b.pick, &theirs), self.who);
                (self.data.npc_view(self.who, (b.base, b.pick, &theirs)), me.map_or(0, |v| v.0.aggression as i32), false, false)
            }
        };
        let Some((ai, reaction)) = view else { return false };
        should_help(&Help {
            same_actor: false,
            assistance: ai.assistance as i32,
            morality: ai.morality as i32,
            b_wanted,
            b_is_teammate: false,
            b_aggression,
            reaction,
            a_teammate: false,
            b_is_player,
            a_attacks_player_on_sight: false,
        })
    }

    /// `CombatManager` 0x1407D16C0: may it join the fight `b` is in, whose group is `members` and whose targets are `targets`?
    fn joins(&self, b: One, members: &[One], targets: &[One]) -> bool {
        self.helps(b) && joins_fight(true, targets.iter().any(|&t| self.helps(t)), members.iter().any(|&m| self.hostile(m)))
    }
}

/// Does `foe` fight `x`?
fn fights(foe: &Fighter, x: One) -> bool {
    match x {
        One::Player(p) => foe.group.contains(&p),
        One::Npc(a) => a.on == Some(foe.form) || foe.on == Some(a.form),
    }
}

/// One pass: who of `cands` (ascending reference order; server-run, in no fight) joins which fight on which side. `live`: a fighter as
/// the story has it; `wanted` (player, crime faction): the faction has the player as its enemy; `sees`: createdfoes.rs `Sight`.
pub fn joins(f: &Fights, cands: &[Standing], live: &dyn Fn(u32) -> Live, wanted: &dyn Fn(u16, u32) -> bool, mut sees: impl FnMut(&Standing, [f32; 3]) -> bool) -> Vec<Join> {
    let mut out: Vec<Join> = Vec::new();
    let players = f.player_poses();
    let spaces: BTreeSet<u32> = cands.iter().map(|c| c.space).collect();
    for space in spaces {
        let fighters = f.fighters(space);
        let foes: Vec<&Fighter> = fighters.iter().filter(|x| !x.ally).collect();
        if foes.is_empty() {
            continue;
        }
        let mut room = NPC_FIGHT_CAP.saturating_sub(f.joined_in(space));
        // the party's side: the players in a fight that is no crime's, and their allies
        let fought: BTreeSet<u16> = foes.iter().filter(|x| !x.on_thieves()).flat_map(|x| x.group.iter().copied()).collect();
        let hunted: BTreeSet<u16> = foes.iter().flat_map(|x| x.only.iter().copied()).filter(|&p| p != NO_PLAYER).collect();
        let party: Vec<(One, [f32; 3])> = players
            .iter()
            .filter(|p| p.1 == space && fought.contains(&p.0))
            .map(|p| (One::Player(p.0), p.2))
            .chain(fighters.iter().filter(|x| x.ally).map(|x| (One::Npc(x), x.pos)))
            .collect();
        for who in cands.iter().filter(|c| c.space == space) {
            if room == 0 {
                break;
            }
            if !f.may_join(who.r) || !f.loads(space, who.pos) {
                continue;
            }
            let cf = f.crime_faction_of(who.r);
            let is_wanted = |p: u16| hunted.contains(&p) || (cf != 0 && wanted(p, cf));
            let a = Asker { data: f.data(), who: (who.base, f.pick_of(who.r), &who.live), live, wanted: &is_wanted };
            if let Some((side, why)) = decide(&a, who, &foes, &party, &mut sees) {
                out.push(Join { who: who.clone(), side, why });
                room -= 1;
            }
        }
    }
    out
}

fn d2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

fn decide(a: &Asker, who: &Standing, foes: &[&Fighter], party: &[(One, [f32; 3])], sees: &mut impl FnMut(&Standing, [f32; 3]) -> bool) -> Option<(Side, String)> {
    let reach = crate::createdfoes::reach(who.exterior);
    let hostile_to_party = a.hostile(One::Player(NO_PLAYER));
    let mut near: Vec<&Fighter> = foes.iter().copied().filter(|b| b.form != who.r && d2(b.pos, who.pos) <= b.reach.powi(2)).collect();
    near.sort_by(|x, y| d2(x.pos, who.pos).total_cmp(&d2(y.pos, who.pos)).then(x.form.cmp(&y.form)));
    // 1. a hostile on sight (never a crime's guard: who fights one fights for the thief, a side the server's fights do not have)
    if !hostile_to_party {
        if let Some(b) = near.iter().find(|b| !b.on_thieves() && a.hostile(One::Npc(b)) && sees(who, b.pos)) {
            return Some((Side::Party { foe: b.form }, format!("it attacks {:08X} on sight, {:.0} away", b.form, d2(b.pos, who.pos).sqrt())));
        }
    }
    // 2. a foe it should help
    for b in &near {
        let mut targets: Vec<One> = b.group.iter().map(|&p| One::Player(p)).collect();
        targets.extend(party.iter().map(|x| x.0).filter(|x| matches!(x, One::Npc(_)) && fights(b, *x)));
        let members: Vec<One> = foes.iter().filter(|m| m.form == b.form || targets.iter().any(|&t| fights(m, t))).map(|&m| One::Npc(m)).collect();
        if !targets.is_empty() && a.joins(One::Npc(b), &members, &targets) && sees(who, b.pos) {
            let side = Side::Foe { beside: b.form, player: b.group.first().copied(), only: b.only.clone() };
            return Some((side, format!("it helps {:08X}, {:.0} away", b.form, d2(b.pos, who.pos).sqrt())));
        }
    }
    // 3. one of the party's side it should help
    if hostile_to_party {
        return None;
    }
    let mut mates: Vec<&(One, [f32; 3])> = party.iter().filter(|x| d2(x.1, who.pos) <= reach * reach).collect();
    mates.sort_by(|x, y| d2(x.1, who.pos).total_cmp(&d2(y.1, who.pos)));
    for &&(b, pos) in &mates {
        let mut on: Vec<&Fighter> = foes.iter().copied().filter(|t| !t.on_thieves() && fights(t, b)).collect();
        on.sort_by(|x, y| d2(x.pos, who.pos).total_cmp(&d2(y.pos, who.pos)).then(x.form.cmp(&y.form)));
        let targets: Vec<One> = on.iter().map(|&t| One::Npc(t)).collect();
        let members: Vec<One> = party.iter().map(|x| x.0).filter(|&m| m == b || on.iter().any(|t| fights(t, m))).collect();
        if let Some(foe) = on.first() {
            if a.joins(b, &members, &targets) && sees(who, pos) {
                let of = match b {
                    One::Player(p) => format!("#{p}"),
                    One::Npc(x) => format!("{:08X}", x.form),
                };
                return Some((Side::Party { foe: foe.form }, format!("it helps {of}, {:.0} away", d2(pos, who.pos).sqrt())));
            }
        }
    }
    None
}

/// Whom the rule never asks: the cast a playing scene has on a package, holds or walks (the engine's scene keeps its actors), and the
/// characters the story restrained (AI.md 26-28: no combat in life state 6).
pub fn busy(st: &crate::story::Story, restrained: &std::collections::BTreeMap<u32, f64>) -> BTreeSet<u32> {
    let mut v = st.scene_package_actors();
    v.extend(st.scene_hold_cast().into_iter().map(|c| c.2));
    v.extend(st.scene_walkers());
    v.extend(restrained.keys().copied());
    v
}
