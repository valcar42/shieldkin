//! (r851) The sky is the server's: the weather of every exterior place, by the engine's own rule, from the game's records
//! (`data/weather.txt`, tools/re/weather_export.py) and the server's clock. No game is asked; every game is sent the answer
//! (clock.rs `weather`, which the client has followed since the world clock) and the package conditions read it (IsPleasant,
//! IsRaining, IsSnowing, GetIsCurrentWeather).
//!
//! The rule, `Sky` 0x1403C1A20 (SkyrimVR.exe 1.4.15, docs/re/AI.md 9.7):
//! - the weather comes from the region of the player's cell with weathers (+0x68), else from the climate (+0x40), by a weighted pick
//!   (0x1402C1050: `draw % sum of chances`; a chance that is a global reads the global);
//! - it is kept for `(255 - volatility) * 22 / 255 + 1` game hours (the climate's TNAM byte +0x7C), then picked again every frame until
//!   another weather comes (picking the current one does not restart the time), so the changes are exactly that far apart;
//! - the new weather's share (+0x1B8) is `hours since the change / (trans delta / 255 * (fWeatherTransMax 0.25 - fWeatherTransMin 0.01) + 0.01)`
//!   up to 1, when the last weather (+0x50) is gone;
//! - with no weather at all, the default weather 0000015E.
//!
//! Because the changes are evenly spaced, the weather is a function of the place and the game hour: no state to save, and a restart, a late
//! joiner and a replay get the same sky. (Not ported: crossing into another region keeps the current weather with the share of its time
//! left when that region has it too, and the first instants of a region: here each region's sky runs on its own.)
use sk_sim::ai::conditions::SkyState;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const DEFAULT_WEATHER: u32 = 0x15E;
const TRANS_MIN: f32 = 0.01;
const TRANS_MAX: f32 = 0.25;
/// `WTHR DATA` flags
const RAINY: u8 = 4;
const SNOW: u8 = 8;
/// so many changes back the chain of picks starts
const BLOCK: i64 = 32;

type Chances = Vec<(u32, u32, u32)>;

#[derive(Default)]
pub struct Data {
    /// weather -> flags, trans delta, precipitation begin fade in, end fade out
    weathers: BTreeMap<u32, [u8; 4]>,
    climates: BTreeMap<u32, (u8, Chances)>,
    regions: BTreeMap<u32, Chances>,
    /// worldspace -> climate, parent, PNAM flags
    worlds: BTreeMap<u32, (u32, u32, u16)>,
    cells: BTreeMap<(u32, i32, i32), u32>,
    /// (r893) the exterior light: weather -> NAM0 Ambient and Sunlight at sunrise/day/sunset/night (WL), its IMSP (WI); climate -> TNAM
    /// times (CT); imagespace -> Sunlight Scale (IM)
    light: BTreeMap<u32, [[u8; 4]; 8]>,
    imsp: BTreeMap<u32, [u32; 4]>,
    times: BTreeMap<u32, [u8; 4]>,
    scale: BTreeMap<u32, f32>,
}

impl Data {
    pub fn parse(text: &str) -> Data {
        let hex = |s: &str| u32::from_str_radix(s, 16).unwrap_or(0);
        let chances = |s: &str| -> Chances {
            s.split(',').filter(|e| *e != "-").map(|e| { let mut p = e.split(':'); (hex(p.next().unwrap_or("")), p.next().and_then(|c| c.parse().ok()).unwrap_or(0), p.next().map_or(0, hex)) }).collect()
        };
        let mut d = Data::default();
        for l in text.lines() {
            let f: Vec<&str> = l.split_whitespace().collect();
            match f.as_slice() {
                ["W", w, a, b, c, e] => {
                    let n = |s: &str| s.parse().unwrap_or(0);
                    d.weathers.insert(hex(w), [n(a), n(b), n(c), n(e)]);
                }
                ["C", c, v, l] => {
                    d.climates.insert(hex(c), (v.parse().unwrap_or(0), chances(l)));
                }
                ["R", r, _, _, l] => {
                    d.regions.insert(hex(r), chances(l));
                }
                ["S", w, c, p, fl] => {
                    d.worlds.insert(hex(w), (hex(c), hex(p), fl.parse().unwrap_or(0)));
                }
                ["WL", w, c @ ..] if c.len() == 8 => {
                    let mut v = [[0u8; 4]; 8];
                    for (i, x) in c.iter().enumerate() {
                        let n = u32::from_str_radix(x, 16).unwrap_or(0);
                        v[i] = n.to_be_bytes();
                    }
                    d.light.insert(hex(w), v);
                }
                ["WI", w, a, b, c, e] => {
                    d.imsp.insert(hex(w), [hex(a), hex(b), hex(c), hex(e)]);
                }
                ["CT", c, a, b, e, f] => {
                    let n = |s: &str| s.parse().unwrap_or(0);
                    d.times.insert(hex(c), [n(a), n(b), n(e), n(f)]);
                }
                ["IM", i, v] => {
                    if let Ok(v) = v.parse::<f32>() {
                        d.scale.insert(hex(i), v);
                    }
                }
                ["X", w, r, xy @ ..] => {
                    for c in xy {
                        if let Some((x, y)) = c.split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))) {
                            d.cells.insert((hex(w), x, y), hex(r));
                        }
                    }
                }
                _ => {}
            }
        }
        d
    }

    /// A worldspace's climate: its own, or its parent's when it uses it (PNAM 0x10).
    fn climate(&self, world: u32) -> u32 {
        let mut w = world;
        for _ in 0..4 {
            match self.worlds.get(&w) {
                Some(&(_, p, fl)) if p != 0 && fl & 0x10 != 0 => w = p,
                Some(&(c, _, _)) => return c,
                None => return 0,
            }
        }
        0
    }

    /// The weather region of the cell at (x, y): the cell's; with none, the parent world's cell there when the world uses its sky cell
    /// (PNAM 0x40).
    pub fn region(&self, world: u32, x: f32, y: f32) -> u32 {
        let c = |v: f32| (v / 4096.0).floor() as i32;
        let mut w = world;
        for _ in 0..4 {
            if let Some(&r) = self.cells.get(&(w, c(x), c(y))) {
                return r;
            }
            match self.worlds.get(&w) {
                Some(&(_, p, fl)) if p != 0 && fl & 0x40 != 0 => w = p,
                _ => return 0,
            }
        }
        0
    }

    /// The sky over (world, region) at `hours` game hours (since the calendar's start). `global`: a chance's GLOB. None: a worldspace
    /// with no climate (no sky: the engine's update returns at once).
    pub fn sky(&self, world: u32, region: u32, hours: f64, global: &dyn Fn(u32) -> Option<f32>) -> Option<SkyState> {
        let (vol, of_climate) = self.climates.get(&self.climate(world))?;
        let list: Vec<(u32, u32)> = self.regions.get(&region).unwrap_or(of_climate).iter().map(|&(w, c, g)| (w, if g == 0 { c } else { global(g).unwrap_or(0.0) as u32 })).filter(|x| x.1 > 0).collect();
        let keep = ((255 - *vol as i32) * 22) as f64 * 0.003921569 + 1.0;
        // (places change out of step with each other)
        let offset = (hash(world, region, -1) % 1000) as f64 / 1000.0 * keep;
        let k = ((hours + offset) / keep).floor() as i64;
        let since = (hours + offset - k as f64 * keep) as f32;
        let (mut cur, mut last) = (DEFAULT_WEATHER, DEFAULT_WEATHER);
        for i in k.div_euclid(BLOCK) * BLOCK - 1..=k {
            last = cur;
            cur = pick(&list, (i >= 0 && list.len() > 1).then_some(cur), hash(world, region, i)).unwrap_or(cur);
        }
        let flags = |w: u32| self.weathers.get(&w).map_or(0, |x| x[0]);
        let trans = self.weathers.get(&cur).map_or(0.0, |x| x[1] as f32) * 0.003921569 * (TRANS_MAX - TRANS_MIN) + TRANS_MIN;
        let pct = since / trans;
        Some(if pct > 1.0 || last == cur { SkyState { current: cur, current_flags: flags(cur), last: 0, last_flags: 0, pct: 1.0 } } else { SkyState { current: cur, current_flags: flags(cur), last, last_flags: flags(last), pct } })
    }

    /// `Sky::IsRaining` 0x1402F5880 / `IsSnowing` 0x1402F5900: the current weather's precipitation has begun to fade in, or the last one's
    /// has not yet faded out.
    fn falling(&self, s: &SkyState, kind: u8) -> bool {
        let w = |f: u32| self.weathers.get(&f);
        w(s.current).is_some_and(|w| w[0] & kind != 0 && s.pct > w[2] as f32 * 0.003921569 * 0.999) || (s.last != 0 && w(s.last).is_some_and(|w| w[0] & kind != 0 && w[3] as f32 * 0.003921569 * 0.999 + 0.001 > s.pct))
    }
    /// (r893) Does `world` have a sky (a climate)?
    pub fn has_sky(&self, world: u32) -> bool {
        self.climates.contains_key(&self.climate(world))
    }

    /// (r893, `SK_EXTERIOR_DETECTION`) The sky's light over (world, x, y) at `hours` game hours (detection's light term outdoors:
    /// sk_sim `exterior_sky`, docs/re/CRIME.md 1b): the weather of the place (`sky`, or `forced`), its colours and imagespaces, the
    /// climate's times. Err: what the data lacks (named; never guessed).
    pub fn exterior_sky(&self, world: u32, x: f32, y: f32, hours: f64, forced: Option<u32>) -> Result<sk_sim::ai::detection::ExteriorSky, String> {
        use sk_sim::ai::detection::{exterior_sky, ClimateTimes, WeatherLight, DEFAULT_IMAGESPACE};
        let s = match forced {
            Some(w) => self.forced(w),
            None => self.sky(world, self.region(world, x, y), hours, &|_| None).ok_or_else(|| format!("{world:08X} has no climate (no sky)"))?,
        };
        let clmt = self.climate(world);
        let times = self.times.get(&clmt).ok_or_else(|| format!("climate {clmt:08X}'s TNAM times (weather.txt CT line)"))?;
        let light = |w: u32| -> Result<WeatherLight, String> {
            let c = self.light.get(&w).ok_or_else(|| format!("weather {w:08X}'s colours (weather.txt WL line)"))?;
            let mut colors = [[[0u8; 4]; 4]; 17];
            for t in 0..4 {
                colors[3][t] = c[t];
                colors[4][t] = c[4 + t];
            }
            let im = self.imsp.get(&w).copied().unwrap_or([0; 4]);
            let mut sunlight_scale = [0.0; 4];
            for t in 0..4 {
                let i = if im[t] != 0 && self.scale.contains_key(&im[t]) { im[t] } else { DEFAULT_IMAGESPACE };
                sunlight_scale[t] = *self.scale.get(&i).ok_or_else(|| format!("imagespace {i:08X}'s Sunlight Scale (weather.txt IM line)"))?;
            }
            Ok(WeatherLight { colors, sunlight_scale })
        };
        let cur = light(s.current)?;
        let last = if s.last != 0 && s.pct < 1.0 { Some(light(s.last)?) } else { None };
        Ok(exterior_sky((hours.rem_euclid(24.0)) as f32, &ClimateTimes(*times), &cur, last.as_ref(), s.pct))
    }

    pub fn raining(&self, s: &SkyState) -> bool {
        self.falling(s, RAINY)
    }
    pub fn snowing(&self, s: &SkyState) -> bool {
        self.falling(s, SNOW)
    }
    /// A weather a script forced (Weather.ForceActive / SetActive), whole.
    pub fn forced(&self, w: u32) -> SkyState {
        SkyState { current: w, current_flags: self.weathers.get(&w).map_or(0, |x| x[0]), last: 0, last_flags: 0, pct: 1.0 }
    }
}

fn hash(a: u32, b: u32, i: i64) -> u32 {
    let mut x = (a as u64) << 32 ^ b as u64 ^ (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for _ in 0..2 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    (x ^ (x >> 31)) as u32
}

/// 0x1402C1050's weighted pick; `not`: the weather that is there (the engine draws again each frame until another comes).
fn pick(list: &[(u32, u32)], not: Option<u32>, draw: u32) -> Option<u32> {
    let sum: u32 = list.iter().filter(|x| Some(x.0) != not).map(|x| x.1).sum();
    let mut n = draw.checked_rem(sum)?;
    for &(w, c) in list.iter().filter(|x| Some(x.0) != not) {
        if n < c {
            return Some(w);
        }
        n -= c;
    }
    None
}

pub fn data() -> &'static Data {
    static D: OnceLock<Data> = OnceLock::new();
    D.get_or_init(|| Data::parse(include_str!("../data/weather.txt")))
}

/// (r851, 12-18) `SK_SERVER_WEATHER` (default on; 0: off, one game decides each worldspace's weather as before, and the conditions on it are refused).
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_SERVER_WEATHER").map_or(true, |v| v != "0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r851_the_sky_is_a_function_of_the_place_and_the_hour() {
        let d = data();
        let none = |_: u32| None;
        // Whiterun's plains (Tamriel 5,-3 is in region 000C5858) and the city's own region
        let r = d.region(0x3C, 5.5 * 4096.0, -2.5 * 4096.0);
        assert_eq!(r, 0xC5858);
        assert_eq!(d.region(0x1A26F, 5.5 * 4096.0, -2.5 * 4096.0), 0x70408);
        let mut seen = BTreeMap::new();
        let (mut blends, mut changes, mut was) = (0, 0, 0);
        for i in 0..24 * 60 * 10 {
            let s = d.sky(0x1A26F, 0x70408, i as f64 / 10.0, &none).unwrap();
            assert!(d.regions[&0x70408].iter().any(|w| w.0 == s.current), "{s:?}");
            blends += (s.last != 0) as u32;
            changes += (s.current != was) as u32;
            was = s.current;
            *seen.entry(s.current).or_insert(0) += 1;
        }
        assert!(seen.len() >= 3 && blends > 0 && changes > 20, "{seen:?} {blends} {changes}");
        // an interior (no climate) has no sky
        assert!(d.sky(0, 0, 1.0, &none).is_none());
    }

    /// (r893) Helgen at noon and at midnight on the real data (weather.txt's WL/WI/CT/IM lines, Skyrim's records): every input from the
    /// data; the sun high at noon and the light in the sun brighter than in the shade, the night darker.
    #[test]
    fn r893_the_sky_lights_helgen_by_the_hour() {
        use sk_sim::ai::detection::{exterior_light_level, ENGINE};
        let d = data();
        let (x, y) = (20100.0, -79478.0); // Helgen's square, Tamriel
        let noon = d.exterior_sky(0x3C, x, y, 24.0 * 40.0 + 12.0, None).expect("every input in weather.txt");
        let night = d.exterior_sky(0x3C, x, y, 24.0 * 40.0, None).expect("every input in weather.txt");
        let dawn = d.exterior_sky(0x3C, x, y, 24.0 * 40.0 + 7.0, None).expect("every input in weather.txt");
        assert!(noon.sun_dir.z < dawn.sun_dir.z, "the sun higher at noon than at 7:00: {:?} {:?}", noon.sun_dir, dawn.sun_dir);
        let eye = sk_sim::state::Vec3::new(x, y, 8600.0);
        let (sun, shade) = (exterior_light_level(eye, &noon, true, &[], &ENGINE), exterior_light_level(eye, &noon, false, &[], &ENGINE));
        let dark = exterior_light_level(eye, &night, false, &[], &ENGINE);
        println!("Helgen noon: sun {sun}, shade {shade}; midnight shade {dark}; factor {} / {}", noon.factor, night.factor);
        assert!(sun > shade && shade > dark && dark >= 0, "{sun} {shade} {dark}");
        // a forced weather is the sky's whole
        assert!(d.exterior_sky(0x3C, x, y, 12.0, Some(0x81A)).is_ok());
        // an interior: no sky, named
        assert!(d.exterior_sky(0, 0.0, 0.0, 12.0, None).is_err());
    }

    #[test]
    fn r851_rain_falls_by_the_weathers_own_fades() {
        let mut d = Data::default();
        d.weathers.insert(1, [RAINY, 0, 128, 128]);
        d.weathers.insert(2, [1, 0, 0, 0]);
        let s = |current, last, pct| SkyState { current, current_flags: 0, last, last_flags: 0, pct };
        assert!(!d.raining(&s(1, 2, 0.4)) && d.raining(&s(1, 2, 0.6)), "fading in");
        assert!(d.raining(&s(2, 1, 0.4)) && !d.raining(&s(2, 1, 0.6)), "fading out");
        assert!(!d.snowing(&s(1, 0, 1.0)));
    }
}
