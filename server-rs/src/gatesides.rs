//! (r1044) Which side of a party gate's box a member is on NOW, for `SK_PARTY_GATE_THROUGH` (and the wall boxes that owe a stage,
//! `SK_PARTY_GATE_WALL_STAGE`): "went through it" means "is on its far side", never "was in it once" (r696: a member who stepped into
//! Helgen Keep's drawbridge box 000BA02E and walked back over the bridge is behind it, and MQ101 500 breaks the bridge).
//!
//! The rule, from what the server has and nothing measured: the main quest's trigger boxes carry their own order, the stage each sets
//! (`Story::trigger_stages_chain`: read from the scripts and the stages' fragments), and the server walks the navmesh. A box's
//! **markers** are the other boxes of its quests: the `NEXT` next ones by stage are ahead of it, the `NEXT` last ones before its own
//! stage behind it. A marker in another space stands at the load door that leads to it (the door nearest to it inside).
//!
//! A marker ahead **tells** the side only if the ground agrees with the stages, from every marker behind: the box comes first on the
//! walk from there (it is nearer than the marker), and that marker behind is not itself nearer to the one ahead by a way round the box.
//! (Helgen: stage 192's box, Hadvar's alone, stands on the street BEFORE stage 190's; and the town is a ring, so from the tower a place
//! across it may be nearer the other way round.)
//!
//! A member at `p` is on the far side when, for some telling marker, her walk to it is shorter than the box's own and does not lead
//! through the box; or for some telling marker of a later box (she ran on: `Row::on`, the later boxes that have neither this box nor a marker
//! behind it on their far side).
//!
//! A box's side is **known** (`Sides::why_not`) only when it has a telling marker and a marker behind it to check that with. Otherwise
//! the side is not guessed: nobody is through that box, the whole party must be in it at once (or its bound brings them), as before the
//! switch. The log says so once per box.
//!
//! A member in another space than the box (she went on through a door: Helgen's keep) is judged where she left the box's space: that is
//! where she comes out again. Positions are the players' own poses as the server has them (`Sides::at`); nothing is asked of a game.
//! (r1140, `SK_GATE_SIDE_BY_SPACE`, default on; `=0` off: only that) When the space she is in holds a later box of the box's quests and no
//! earlier one, she is on the far side whatever that last pose says: the story's order put that space after the box (batch-1230-0012,
//! 000D8C81: Clara stood in the keep's hall and his last pose in the yard read as the near side, so the bound took him out again).
//! LIMIT: the navmesh does not know a door that is shut or a bridge that broke; a walk over it counts.

use crate::gamedata::navmesh::Navmeshes;
use crate::partygate::Place;
use crate::respawnspot::{Mate, Spot};
use crate::story::Story;
use crate::storytrig::Triggers;
use std::collections::{BTreeMap, BTreeSet};

/// The markers looked at each way: enough to pass one whose box has no floor, few enough to walk to on a story tick.
const NEXT: usize = 3;
/// Route points this far apart: under the thinnest box plus the body (`partygate::GROW` each side), so no walk steps over a box.
const STEP: f32 = 24.0;
/// The most triangles one walk may search.
const NODES: usize = 200_000;
/// A member is judged again once she has moved a body's width, or a quarter of the way to the box when she is far from it: she cannot
/// have changed sides on less.
const MOVED: f32 = 36.0;

#[derive(Clone, Copy, Debug)]
struct Mark {
    stage: u16,
    volume: u32,
    place: Place,
}

/// A box whose side is known: its place and its telling markers, each a point in its space with the box's own walk there (units).
#[derive(Clone, Debug)]
struct Row {
    place: Place,
    tell: Vec<Told>,
    /// the later boxes that put neither this box nor any marker behind it on their far side: past one of them is past this box
    on: Vec<u32>,
}

/// A marker: its box, its point in the row's space, the row's box's own walk there.
type Told = (u32, [f32; 3], f32);

#[derive(Default)]
pub struct Sides {
    marks: BTreeMap<u32, Vec<Mark>>,
    /// box -> (quest, stage) it sets, by itself or through a stage's fragment
    of: BTreeMap<u32, Vec<(u32, u16)>>,
    rows: BTreeMap<u32, Result<Row, String>>,
    /// a box's floor point (`floor`)
    floors: BTreeMap<u32, Option<[f32; 3]>>,
    /// (player, space) -> the last pose there
    at: BTreeMap<(u32, u32), [f32; 3]>,
    /// (r1140) player -> the space of the last pose
    now: BTreeMap<u32, u32>,
    /// (r1140) `SK_GATE_SIDE_BY_SPACE`, set by `read`
    pub by_space: bool,
    /// (box, player) -> where last judged, and the answer
    kept: BTreeMap<(u32, u32), ([f32; 3], bool)>,
}

fn length(w: &[[f32; 3]]) -> f32 {
    w.windows(2).map(|s| dist(s[0], s[1])).sum()
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt()
}

impl Sides {
    /// The main quest's boxes and the stages they set, from the story's scripts.
    pub fn read(st: &mut Story, trig: &Triggers) -> Sides {
        let mut s = Sides { by_space: std::env::var("SK_GATE_SIDE_BY_SPACE").map_or(true, |v| v != "0"), ..Sides::default() }; // (r1140, 12-29)
        for v in trig.forms() {
            let Some(place) = trig.place(v) else { continue };
            let own = st.trigger_stages_static(v);
            if own.is_empty() {
                continue;
            }
            for &(q, stage) in &own {
                s.marks.entry(q).or_default().push(Mark { stage, volume: v, place });
            }
            s.of.insert(v, st.trigger_stages_chain(&own));
        }
        s
    }

    /// A player's pose.
    pub fn at(&mut self, who: u32, space: u32, pos: [f32; 3]) {
        self.at.insert((who, space), pos);
        self.now.insert(who, space);
    }

    /// A player left the game: nothing is known of where they stood.
    pub fn gone(&mut self, who: u32) {
        self.at.retain(|k, _| k.0 != who);
        self.now.remove(&who);
        self.kept.retain(|k, _| k.1 != who);
    }

    /// Every box of the table, ascending.
    pub fn boxes(&self) -> Vec<u32> {
        self.of.keys().copied().collect()
    }

    /// Why the far side of `volume` is not known; None: it is.
    pub fn why_not(&mut self, st: &Story, volume: u32) -> Option<String> {
        self.learn(st, volume);
        self.rows[&volume].as_ref().err().cloned()
    }

    /// The markers that tell `volume`'s far side (the log's and the tests').
    pub fn told_by(&mut self, st: &Story, volume: u32) -> Vec<u32> {
        self.learn(st, volume);
        self.rows[&volume].as_ref().map(|r| r.tell.iter().map(|t| t.0).collect()).unwrap_or_default()
    }

    fn learn(&mut self, st: &Story, volume: u32) {
        if !self.rows.contains_key(&volume) {
            // (a marker's row is learnt within this one's: one that comes back to this box finds it not known yet)
            self.rows.insert(volume, Err("being worked out".into()));
            let r = self.row(st, volume);
            self.rows.insert(volume, r);
        }
    }

    fn floor(&mut self, st: &Story, nav: &Navmeshes, m: &Mark) -> Option<[f32; 3]> {
        *self.floors.entry(m.volume).or_insert_with(|| floor(st, nav, &m.place))
    }

    /// Where a marker stands for a box in `space`: its floor, or, in another space, the load door in `space` that leads to it, the one
    /// nearest to it inside.
    fn point(&mut self, st: &Story, nav: &Navmeshes, m: &Mark, space: u32) -> Option<[f32; 3]> {
        let there = self.floor(st, nav, m)?;
        if m.place.space == space {
            return Some(there);
        }
        let doors = st.model().doors.iter().filter(|d| d.0 == space && d.2 == m.place.space);
        doors.filter_map(|d| walk(st, nav, m.place.space, d.3, there).map(|w| (length(&w), d.1))).min_by(|a, b| a.0.total_cmp(&b.0)).map(|x| x.1)
    }

    fn row(&mut self, st: &Story, volume: u32) -> Result<Row, String> {
        let nav = st.navmesh().ok_or("the server has no navmesh")?;
        let of = self.of.get(&volume).cloned().ok_or("it sets no main-quest stage")?;
        let me = self.marks.values().flatten().find(|m| m.volume == volume).copied().ok_or("it is not placed")?;
        let place = me.place;
        let from = self.floor(st, nav, &me).ok_or("no floor of the navmesh is in it")?;
        let (mut tell, mut behind): (Vec<Told>, Vec<Told>) = Default::default();
        let mut later_ones: BTreeSet<u32> = BTreeSet::new();
        for (q, stage) in of {
            let mut all: Vec<Mark> = self.marks.get(&q).into_iter().flatten().filter(|m| m.volume != volume && m.stage != stage).copied().collect();
            all.sort_by_key(|m| (m.stage.abs_diff(stage), m.volume));
            // (behind: only in the order of a stage the box sets itself; a quest its fragment moves on may have come here another way,
            // as MQ101 to Helgen on the cart)
            let own = self.marks.get(&q).into_iter().flatten().any(|m| m.volume == volume && m.stage == stage);
            later_ones.extend(all.iter().filter(|m| m.stage > stage).map(|m| m.volume));
            for (later, to) in [(true, &mut tell), (false, &mut behind)] {
                let mut n = 0;
                for m in all.iter().filter(|m| (m.stage > stage) == later && (later || own)) {
                    if n == NEXT {
                        break;
                    }
                    if to.iter().any(|t| t.0 == m.volume) {
                        continue;
                    }
                    let Some(p) = self.point(st, nav, m, place.space) else { continue };
                    let Some(w) = walk(st, nav, place.space, from, p) else { continue };
                    to.push((m.volume, p, length(&w)));
                    n += 1;
                }
            }
        }
        if tell.is_empty() {
            return Err("no later box of its quest can be walked to from it".into());
        }
        if behind.is_empty() {
            return Err("no earlier box of its quest can be walked to from it: nothing says which side is the near one".into());
        }
        tell.retain(|m| {
            behind.iter().all(|b| {
                let first = walk(st, nav, place.space, b.1, m.1).is_none_or(|w| length(&w) > b.2);
                first && !nearer(st, nav, &place, b.1, m)
            })
        });
        if tell.is_empty() {
            return Err("the ground does not agree with the stages: from a box before it, every later box comes first or has a way round it".into());
        }
        let on = later_ones.into_iter().filter(|&m| {
            self.learn(st, m);
            std::iter::once(from).chain(behind.iter().map(|b| b.1)).all(|q| self.past(st, m, place.space, q) == Some(false))
        });
        let on = on.collect();
        Ok(Row { place, tell, on })
    }

    /// (r1140) `space` is not the box's and lies past it: a box there sets, by itself or through a stage's fragment, a later stage of a quest
    /// this box moves on, and none there sets an earlier one. (Helgen: the yard's boxes are MQ101DragonAttack's, 000D8C81 its 160; the keep's
    /// first boxes, 00103AF5 and 00103AF4, set its 200 through MQ101 220's and 210's fragments.)
    pub fn space_ahead(&self, volume: u32, space: u32) -> bool {
        let Some(of) = self.of.get(&volume) else { return false };
        let (mut there, mut later) = (BTreeSet::new(), false);
        for m in self.marks.values().flatten() {
            if m.volume == volume && m.place.space == space {
                return false;
            }
            if m.place.space == space {
                there.insert(m.volume);
            }
        }
        for (q, s) in there.iter().filter_map(|v| self.of.get(v)).flatten() {
            for (_, own) in of.iter().filter(|o| o.0 == *q) {
                if s < own {
                    return false;
                }
                later |= s > own;
            }
        }
        later
    }

    /// Is `who` on the far side of `volume` now?
    pub fn far(&mut self, st: &Story, volume: u32, who: u32) -> bool {
        self.learn(st, volume);
        let Ok(row) = &self.rows[&volume] else { return false };
        let (space, centre, reach) = (row.place.space, row.place.centre, row.place.reach);
        if self.by_space && self.now.get(&who).is_some_and(|&s| s != space && self.space_ahead(volume, s)) {
            return true;
        }
        let Some(&p) = self.at.get(&(who, space)) else { return false };
        let slack = MOVED.max(0.25 * (dist(p, centre) - reach));
        if let Some((_, was)) = self.kept.get(&(volume, who)).filter(|(q, _)| dist(*q, p) < slack) {
            return *was;
        }
        let far = self.far_at(st, volume, space, p) == Some(true);
        self.kept.insert((volume, who), (p, far));
        far
    }

    /// Is the point `p` in `space` on the far side of `volume`? None: the side is not known, or `space` is not the box's.
    pub fn far_at(&mut self, st: &Story, volume: u32, space: u32, p: [f32; 3]) -> Option<bool> {
        self.learn(st, volume);
        let near = self.past(st, volume, space, p)?;
        let on = &self.rows[&volume].as_ref().ok()?.on;
        Some(near || on.iter().any(|m| self.past(st, *m, space, p) == Some(true)))
    }

    /// `far_at` by the box's own telling markers alone.
    fn past(&self, st: &Story, volume: u32, space: u32, p: [f32; 3]) -> Option<bool> {
        let nav = st.navmesh()?;
        let row = self.rows.get(&volume)?.as_ref().ok().filter(|r| r.place.space == space)?;
        Some(row.tell.iter().any(|m| nearer(st, nav, &row.place, p, m)))
    }

    /// Work out every box's row now: at the server's start, for the walks of one row may take most of a second.
    pub fn learn_all(&mut self, st: &Story) {
        for v in self.boxes() {
            self.learn(st, v);
        }
    }

    /// The bound's spot for a straggler when nobody is in the box and its anchors `mates` are past it (`partygate::spot`): beside one of
    /// them, but never on the box's near side, or the box would fire with this member behind it: then a checked spot in the box itself.
    #[allow(clippy::too_many_arguments)]
    pub fn spot(&mut self, st: &Story, nav: Option<&Navmeshes>, volume: u32, mates: &[Mate], me: Option<(u32, [f32; 3])>, foes: Vec<(u32, [f32; 3])>, taken: &[(u32, [f32; 3])], held: Option<Place>) -> Result<Spot, Vec<String>> {
        let s = crate::partygate::spot(Some(st), nav, mates, me, foes.clone(), taken, held)?;
        let in_it = held.is_some_and(|h| h.space == s.space && h.shape.is_some_and(|b| b.holds(h.centre, s.pos)));
        if !in_it && self.far_at(st, volume, s.space, s.pos) == Some(false) {
            return crate::partygate::spot(Some(st), nav, &[], me, foes, taken, held);
        }
        Ok(s)
    }

    /// `Gates::side_asks` answered: the pairs whose member is on the box's far side now; `inside`: the players in a box.
    pub fn answer(&mut self, st: &Story, asks: &BTreeSet<(u32, u32)>, inside: impl Fn(u32) -> Vec<u32>) -> BTreeSet<(u32, u32)> {
        asks.iter().copied().filter(|&(v, who)| !inside(v).contains(&who) && self.far(st, v, who)).collect()
    }
}

fn world_cell(st: &Story, space: u32) -> (u32, u32) {
    if st.is_interior(space) { (0, space) } else { (space, 0) }
}

/// The floor in a box: the navmesh point inside it nearest its middle (its middle itself may stand over a hole, a wall or a bridge).
fn floor(st: &Story, nav: &Navmeshes, p: &Place) -> Option<[f32; 3]> {
    let (w, c) = world_cell(st, p.space);
    let s = p.shape?;
    let near = |a: &[f32; 3], b: &[f32; 3]| dist(*a, p.centre).total_cmp(&dist(*b, p.centre));
    if let Some((_, _, z)) = nav.locate(w, c, p.centre, p.reach + 200.0).filter(|l| s.holds(p.centre, [p.centre[0], p.centre[1], l.2])) {
        return Some([p.centre[0], p.centre[1], z]);
    }
    let inside = nav.triangles_near(w, c, p.centre, p.reach).into_iter().map(|t| t.2).filter(|t| s.holds(p.centre, *t)).min_by(near);
    let thin = s.half[0].min(s.half[1]) < 150.0;
    inside.or_else(|| {
        // (a box thinner than the triangles under it: points across it)
        if !thin {
            return None;
        }
        let n = 6;
        let at = |i: i32, j: i32| [p.centre[0] + p.reach * i as f32 / n as f32, p.centre[1] + p.reach * j as f32 / n as f32, p.centre[2]];
        let points = (-n..=n).flat_map(|i| (-n..=n).map(move |j| (i, j))).map(|(i, j)| at(i, j)).filter(|q| s.holds(p.centre, [q[0], q[1], p.centre[2]]));
        points.filter_map(|q| nav.locate(w, c, q, p.reach + 200.0).map(|l| [q[0], q[1], l.2])).filter(|q| s.holds(p.centre, *q)).min_by(near)
    })
}

fn walk(st: &Story, nav: &Navmeshes, space: u32, a: [f32; 3], b: [f32; 3]) -> Option<Vec<[f32; 3]>> {
    let (world, cell) = world_cell(st, space);
    nav.route(world, cell, a, b, STEP, NODES)
}

/// Whether `p` is nearer to the marker than the box is, by a walk that does not lead through the box.
fn nearer(st: &Story, nav: &Navmeshes, b: &Place, p: [f32; 3], m: &Told) -> bool {
    dist(p, m.1) < m.2
        && walk(st, nav, b.space, p, m.1).is_some_and(|w| length(&w) < m.2 && !w.iter().any(|x| b.shape.is_none_or(|s| s.holds(b.centre, *x))))
}
