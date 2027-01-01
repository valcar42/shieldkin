//! Where detection's two renderer inputs come from indoors (docs/re/AI.md 11.8), SkyrimVR.exe 1.4.15:
//!
//! - **Sky +0xCC** (the Ambient colour, detection::light_level's `sky_ambient`): `Sky::sub_1403B2250` 0x1403C1FF0 in
//!   interior mode takes the lighting template of the player's room (`BSExtraDataList::GetRoomLightingTemplate` on the
//!   room markers at Sky +0x30 / +0x34), else Sky's own template (+0x28), else the player's cell
//!   (`TESObjectCELL::sub_140262C90` 0x140274230): the template's ambient (`BGSLightingTemplate +0x20`) when the cell's
//!   XCLL inherit flags have bit 0 and the cell has a template (LTMP), else the XCLL ambient. Each byte / 255.
//! - **The directional factor** (DAT_1434234C0 +0xF0, detection::LightInputs::directional_factor): the current
//!   imagespace data's HDR Sunlight Scale (`ImageSpaceBaseData` +0x18; the IMGS HNAM's 7th float, loaded at the form's
//!   +0x20 by `TESImageSpace::ReadFromFileStream` 0x1402603F0). `Sky::Update` 0x1403C1410 sets the base from the
//!   player's room imagespace, else the cell's (`TESObjectCELL::GetTESImageSpace` 0x1402773A0: an interior that does not
//!   behave like an exterior takes its XCIM, else the default imagespace 0x167; otherwise the weather's blend).
//!   Imagespace modifiers (IMAD) running at the time change the current value; not modelled.
//!
//! Data: tools/re/detection_export.py (`detection.txt`: CX, LT, IM lines).

/// A colour as the engine keeps it (RGBA bytes, little-endian u32) in 0..1 per channel (x 0.003921569).
pub fn color(rgba: u32) -> [f32; 3] {
    let k = 0.003921569f32;
    [(rgba & 0xFF) as f32 * k, ((rgba >> 8) & 0xFF) as f32 * k, ((rgba >> 16) & 0xFF) as f32 * k]
}

/// An interior cell's lighting as detection needs it (XCLL: ambient at 0, inherit flags at 0x58; LTMP; XCIM; DATA flags).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellLighting {
    /// DATA flags: 0x1 interior, 0x100 behaves like an exterior
    pub flags: u16,
    pub xcll_ambient: Option<u32>,
    pub inherit: u32,
    /// LTMP: the lighting template's ambient (LGTM DATA's first u32), when the cell has one
    pub template_ambient: Option<u32>,
    /// XCIM
    pub imagespace: Option<u32>,
}

/// `TESObjectCELL::sub_140262C90`: the cell's ambient (0 for an exterior or a cell without lighting data).
pub fn cell_ambient(c: &CellLighting) -> [f32; 3] {
    if c.flags & 1 == 0 {
        return color(0);
    }
    let Some(x) = c.xcll_ambient else { return color(0) };
    match c.template_ambient {
        Some(t) if c.inherit & 1 != 0 => color(t),
        _ => color(x),
    }
}

/// Sky +0xCC indoors: the player's room's lighting template ambient, else Sky's template's, else the cell's.
pub fn interior_ambient(room_template_ambient: Option<u32>, sky_template_ambient: Option<u32>, cell: &CellLighting) -> [f32; 3] {
    match room_template_ambient.or(sky_template_ambient) {
        Some(a) => color(a),
        None => cell_ambient(cell),
    }
}

/// The default imagespace (`TESForm::LookupFormById(0x167)` in GetTESImageSpace).
pub const DEFAULT_IMAGESPACE: u32 = 0x167;

/// Which IMGS an interior's imagespace data comes from: the player's room's, else the cell's XCIM, else the default.
/// None = the weather's blend (an exterior, or an interior that behaves like one).
pub fn interior_imagespace(room_imagespace: Option<u32>, cell: &CellLighting) -> Option<u32> {
    if let Some(r) = room_imagespace {
        return Some(r);
    }
    if cell.flags & 0x101 != 1 {
        return None;
    }
    Some(cell.imagespace.unwrap_or(DEFAULT_IMAGESPACE))
}

/// IMGS HNAM (ImageSpaceBaseData::HDR).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hdr {
    pub eye_adapt_speed: f32,
    pub bloom_blur_radius: f32,
    pub bloom_threshold: f32,
    pub bloom_scale: f32,
    pub receive_bloom_threshold: f32,
    pub white: f32,
    pub sunlight_scale: f32,
    pub sky_scale: f32,
    pub eye_adapt_strength: f32,
}

impl Hdr {
    pub fn from_floats(v: &[f32]) -> Option<Hdr> {
        let v: [f32; 9] = v.get(..9)?.try_into().ok()?;
        Some(Hdr {
            eye_adapt_speed: v[0],
            bloom_blur_radius: v[1],
            bloom_threshold: v[2],
            bloom_scale: v[3],
            receive_bloom_threshold: v[4],
            white: v[5],
            sunlight_scale: v[6],
            sky_scale: v[7],
            eye_adapt_strength: v[8],
        })
    }
    /// detection::LightInputs::directional_factor
    pub fn directional_factor(&self) -> f32 {
        self.sunlight_scale
    }
}

/// From detection.txt: a cell's lighting (CX, with its template's LT line), and an imagespace's HDR (IM).
pub fn parse_cell(text: &str, cell: u32) -> Option<CellLighting> {
    let field = |l: &str, k: &str| l.split_whitespace().find_map(|w| w.strip_prefix(k)).map(str::to_string);
    let bytes = |h: &str| -> Option<Vec<u8>> { (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect() };
    let u32_at = |b: &[u8], o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    let l = text.lines().find(|l| l.starts_with(&format!("CX {cell:08X} ")))?;
    let flags_b = bytes(&field(l, "flags=")?)?;
    let flags = flags_b.first().copied().unwrap_or(0) as u16 | (flags_b.get(1).copied().unwrap_or(0) as u16) << 8;
    let xcll = field(l, "xcll=").filter(|x| x != "-").and_then(|x| bytes(&x));
    let ltmp = field(l, "ltmp=").and_then(|x| u32::from_str_radix(&x, 16).ok()).filter(|&t| t != 0);
    let xcim = field(l, "xcim=").and_then(|x| u32::from_str_radix(&x, 16).ok()).filter(|&t| t != 0);
    let template_ambient = ltmp.and_then(|t| {
        let lt = text.lines().find(|l| l.starts_with(&format!("LT {t:08X} ")))?;
        u32_at(&bytes(&field(lt, "data=")?)?, 0)
    });
    Some(CellLighting {
        flags,
        xcll_ambient: xcll.as_deref().and_then(|b| u32_at(b, 0)),
        inherit: xcll.as_deref().and_then(|b| u32_at(b, 0x58)).unwrap_or(0),
        template_ambient,
        imagespace: xcim,
    })
}

pub fn parse_imagespace(text: &str, imgs: u32) -> Option<Hdr> {
    let l = text.lines().find(|l| l.starts_with(&format!("IM {imgs:08X} ")))?;
    let v: Vec<f32> = l.split_whitespace().find_map(|w| w.strip_prefix("hnam="))?.split(',').filter_map(|x| x.parse().ok()).collect();
    Hdr::from_floats(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_rules() {
        let c = CellLighting { flags: 1, xcll_ambient: Some(0x0030_302D), inherit: 0, template_ambient: Some(0x0050_4641), imagespace: None };
        assert_eq!(cell_ambient(&c), color(0x0030_302D), "no inherit bit: the cell's own");
        let inh = CellLighting { inherit: 1, ..c };
        assert_eq!(cell_ambient(&inh), color(0x0050_4641), "inherit bit 0 with a template: the template's");
        assert_eq!(cell_ambient(&CellLighting { template_ambient: None, ..inh }), color(0x0030_302D), "no template: the cell's");
        assert_eq!(interior_ambient(Some(0x0000_00FF), None, &c), [1.0, 0.0, 0.0], "the room's template first");
        assert_eq!(cell_ambient(&CellLighting { flags: 0, ..c }), [0.0; 3], "an exterior has none here");
        assert_eq!(interior_imagespace(None, &c), Some(DEFAULT_IMAGESPACE));
        assert_eq!(interior_imagespace(None, &CellLighting { flags: 0x101, ..c }), None, "behaves like an exterior: the weather's");
    }

    /// The Sleeping Giant Inn (0x133C6) from detection.txt (tools/re/detection_export.py; skipped where it is not on this
    /// machine): its XCLL inherits the ambient from template 0xA1196; its imagespace is 0x59B60 with Sunlight Scale 1.5.
    #[test]
    fn the_inn_from_the_export() {
        let Some(text) = crate::ai::test_data("detection.txt") else { return };
        let c = parse_cell(&text, 0x133C6).expect("the inn");
        assert!(c.inherit & 1 != 0 && c.template_ambient.is_some());
        let a = interior_ambient(None, None, &c);
        let k = 0.003921569f32;
        assert_eq!(a, [0x2D as f32 * k, 0x30 as f32 * k, 0x30 as f32 * k]);
        // detection's indoor ambient term: min(iLightLevelInteriorMod 25, (int)(100 x max channel)) = 18
        assert_eq!(((100.0 * a[1].max(a[2]).max(a[0])) as i32).min(25), 18);
        let imgs = interior_imagespace(None, &c).unwrap();
        assert_eq!(imgs, 0x59B60);
        assert_eq!(parse_imagespace(&text, imgs).unwrap().directional_factor(), 1.5);
        assert_eq!(parse_imagespace(&text, DEFAULT_IMAGESPACE).unwrap().sunlight_scale, 1.0);
    }
}
