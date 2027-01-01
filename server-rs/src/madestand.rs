//! (r1087, 2026-12-27) The driver of a body the server makes at run time that only stands: MQ105's phantoms (phantoms.rs), a gym fixture's
//! `made` character. fights.rs `spawn_passive` gives such a body a NetId and a kSpawn, and no fight. Before this nothing on the server had it
//! after that: no list named it (`shieldkin.npc server`) and no batch streamed it. Each game put its copy up, held it by the default hold
//! alone and said, 5 s on, "the server has not named it (a server bug: no driver and not kept)". Build 472's stall-mq105-80-push
//! (batch 27 Dec, 16:11Z): FE000002 and FE000003, 6.0 and 6.3 s up before a shout, on all three screens; FE000001 fell after 4.1 s, unsaid.
//!
//! Standing is what the engine has a phantom do: NPC_ 0002F2DC has one package, 0004D364 DefaultStayAtCurrentLocationSkipFallout (its place:
//! where it is). Its heading is the spawn's, 0: how the engine's summon turns it is not decompiled (phantoms.rs says the same of its spot).
//!
//! It leaves here when it falls (its death is the ledger's fact), is taken away, or a fight has it (that fight's from then on; a fight that
//! lets it go hands it to the kept list, norun.rs, as any other: it may stand elsewhere by then).
use std::collections::BTreeMap;

/// `SK_MADE_STANDS` (default on; 0: off, as before): a body the server made to stand has a driver: named to every game and streamed.
pub fn on() -> bool {
    std::env::var("SK_MADE_STANDS").map_or(true, |v| v.trim() != "0") // (r1087, 12-27) default on; 0: off
}

/// The bodies standing now, by NetId: (space, position, heading in radians).
#[derive(Default, Debug)]
pub struct Standing {
    by: BTreeMap<u32, (u32, [f32; 3], f32)>,
}

impl Standing {
    /// `net`, just made at `pos` in `space`, stands there. False: nothing changed (the switch is off, or no body was made: 0).
    pub fn stand(&mut self, net: u32, space: u32, pos: [f32; 3], yaw: f32) -> bool {
        self.stand_if(on(), net, space, pos, yaw)
    }

    fn stand_if(&mut self, on: bool, net: u32, space: u32, pos: [f32; 3], yaw: f32) -> bool {
        if !on || net == 0 || space == 0 {
            return false;
        }
        self.by.insert(net, (space, pos, yaw));
        true
    }

    pub fn leave(&mut self, net: u32) {
        self.by.remove(&net);
    }

    pub fn forms(&self) -> Vec<u32> {
        self.by.keys().copied().collect()
    }

    pub fn place(&self, net: u32) -> Option<(u32, [f32; 3])> {
        self.by.get(&net).map(|&(s, p, _)| (s, p))
    }

    /// What the games are shown, by space: (form, position, yaw, flags, furniture), as every server driver's stream.
    pub fn stream(&self) -> BTreeMap<u32, Vec<(u32, [f32; 3], f32, u8, u32)>> {
        let mut out: BTreeMap<u32, Vec<_>> = BTreeMap::new();
        for (&f, &(space, pos, yaw)) in &self.by {
            out.entry(space).or_default().push((f, pos, yaw, 0, 0));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_made_body_is_driven_where_it_was_made_until_it_leaves() {
        let mut s = Standing::default();
        assert!(!s.stand_if(false, 0xFE00_0001, 0x87764, [1.0; 3], 0.0) && s.forms().is_empty(), "off: no driver, as before");
        assert!(!s.stand_if(true, 0, 0x87764, [1.0; 3], 0.0), "none was made");
        assert!(s.stand_if(true, 0xFE00_0001, 0x87764, [1.0; 3], 0.5));
        assert!(s.stand_if(true, 0xFE00_0002, 0x3C, [2.0; 3], 0.0));
        assert_eq!(s.place(0xFE00_0001), Some((0x87764, [1.0; 3])));
        assert_eq!(s.stream()[&0x87764], vec![(0xFE00_0001, [1.0; 3], 0.5, 0, 0)]);
        s.leave(0xFE00_0001);
        assert_eq!(s.forms(), vec![0xFE00_0002]);
        assert!(!s.stream().contains_key(&0x87764));
    }
}
