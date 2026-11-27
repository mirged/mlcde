//! Key/button spec parsing ("Mod+Shift+Return") and keysym <-> keycode mapping.

use x11rb::protocol::xproto::{KeyButMask, ModMask};

pub const SHIFT: u16 = 1;
pub const LOCK: u16 = 2;
pub const CONTROL: u16 = 4;
pub const MOD1: u16 = 8;
pub const MOD2: u16 = 16;
pub const MOD3: u16 = 32;
pub const MOD4: u16 = 64;
pub const MOD5: u16 = 128;
pub const ALL_MODS: u16 = SHIFT | CONTROL | MOD1 | MOD2 | MOD3 | MOD4 | MOD5;

pub const XK_NUM_LOCK: u32 = 0xff7f;

/// Named keysyms we understand. Single printable ASCII characters are handled
/// separately (their keysym equals their code point), as are `0x...` literals.
const NAMED: &[(&str, u32)] = &[
    ("space", 0x20),
    ("exclam", 0x21),
    ("quotedbl", 0x22),
    ("numbersign", 0x23),
    ("dollar", 0x24),
    ("percent", 0x25),
    ("ampersand", 0x26),
    ("apostrophe", 0x27),
    ("parenleft", 0x28),
    ("parenright", 0x29),
    ("asterisk", 0x2a),
    ("plus", 0x2b),
    ("comma", 0x2c),
    ("minus", 0x2d),
    ("period", 0x2e),
    ("slash", 0x2f),
    ("colon", 0x3a),
    ("semicolon", 0x3b),
    ("less", 0x3c),
    ("equal", 0x3d),
    ("greater", 0x3e),
    ("question", 0x3f),
    ("at", 0x40),
    ("bracketleft", 0x5b),
    ("backslash", 0x5c),
    ("bracketright", 0x5d),
    ("asciicircum", 0x5e),
    ("underscore", 0x5f),
    ("grave", 0x60),
    ("braceleft", 0x7b),
    ("bar", 0x7c),
    ("braceright", 0x7d),
    ("asciitilde", 0x7e),
    ("BackSpace", 0xff08),
    ("Tab", 0xff09),
    ("Return", 0xff0d),
    ("Enter", 0xff0d),
    ("Pause", 0xff13),
    ("Scroll_Lock", 0xff14),
    ("Escape", 0xff1b),
    ("Delete", 0xffff),
    ("Home", 0xff50),
    ("Left", 0xff51),
    ("Up", 0xff52),
    ("Right", 0xff53),
    ("Down", 0xff54),
    ("Prior", 0xff55),
    ("Page_Up", 0xff55),
    ("Next", 0xff56),
    ("Page_Down", 0xff56),
    ("End", 0xff57),
    ("Print", 0xff61),
    ("Insert", 0xff63),
    ("Menu", 0xff67),
    ("Num_Lock", 0xff7f),
    ("KP_Enter", 0xff8d),
    ("KP_Add", 0xffab),
    ("KP_Subtract", 0xffad),
    ("KP_Multiply", 0xffaa),
    ("KP_Divide", 0xffaf),
    ("Caps_Lock", 0xffe5),
    ("XF86MonBrightnessUp", 0x1008ff02),
    ("XF86MonBrightnessDown", 0x1008ff03),
    ("XF86AudioLowerVolume", 0x1008ff11),
    ("XF86AudioMute", 0x1008ff12),
    ("XF86AudioRaiseVolume", 0x1008ff13),
    ("XF86AudioPlay", 0x1008ff14),
    ("XF86AudioStop", 0x1008ff15),
    ("XF86AudioPrev", 0x1008ff16),
    ("XF86AudioNext", 0x1008ff17),
    ("XF86AudioPause", 0x1008ff31),
    ("XF86AudioMicMute", 0x1008ffb2),
    ("XF86Calculator", 0x1008ff1d),
    ("XF86Explorer", 0x1008ff5d),
    ("XF86Search", 0x1008ff1b),
    ("XF86HomePage", 0x1008ff18),
    ("XF86Mail", 0x1008ff19),
    ("XF86PowerOff", 0x1008ff2a),
    ("XF86Sleep", 0x1008ff2f),
    ("XF86TouchpadToggle", 0x1008ffa9),
    ("XF86Display", 0x1008ff59),
];

pub fn keysym_from_name(name: &str) -> Option<u32> {
    if let Some(hex) = name.strip_prefix("0x") {
        return u32::from_str_radix(hex, 16).ok();
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.clone().next())
        && c.is_ascii_graphic()
    {
        return Some(c.to_ascii_lowercase() as u32);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok())
        && (1..=35).contains(&n)
    {
        return Some(0xffbe + n - 1);
    }
    NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, s)| *s)
}

fn modifier_from_name(name: &str, modkey: u16) -> Option<u16> {
    Some(match name.to_ascii_lowercase().as_str() {
        "mod" => modkey,
        "shift" => SHIFT,
        "control" | "ctrl" => CONTROL,
        "mod1" | "alt" => MOD1,
        "mod2" => MOD2,
        "mod3" => MOD3,
        "mod4" | "super" | "win" | "logo" => MOD4,
        "mod5" | "altgr" => MOD5,
        _ => return None,
    })
}

pub fn parse_modkey(name: &str) -> Result<u16, String> {
    modifier_from_name(name, MOD4).ok_or_else(|| format!("unknown modifier '{name}'"))
}

/// Parses "Mod+Shift+q" into (modifier mask, last component).
fn split_spec(spec: &str, modkey: u16) -> Result<(u16, String), String> {
    // A trailing "+" means the plus key itself ("Mod++").
    let (head, last) = if let Some(h) = spec.strip_suffix("++") {
        (h, "plus".to_string())
    } else {
        match spec.rsplit_once('+') {
            Some((h, l)) => (h, l.to_string()),
            None => ("", spec.to_string()),
        }
    };
    let mut mods = 0;
    for part in head.split('+').filter(|p| !p.is_empty()) {
        mods |=
            modifier_from_name(part.trim(), modkey).ok_or_else(|| format!("unknown modifier '{part}' in '{spec}'"))?;
    }
    if last.is_empty() {
        return Err(format!("missing key in '{spec}'"));
    }
    Ok((mods, last))
}

pub fn parse_key_spec(spec: &str, modkey: u16) -> Result<(u16, u32), String> {
    let (mods, key) = split_spec(spec, modkey)?;
    let sym = keysym_from_name(key.trim()).ok_or_else(|| format!("unknown key '{key}' in '{spec}'"))?;
    Ok((mods, sym))
}

pub fn parse_button_spec(spec: &str, modkey: u16) -> Result<(u16, u8), String> {
    let (mods, b) = split_spec(spec, modkey)?;
    let b = b.trim().to_ascii_lowercase();
    let b = b.strip_prefix("button").unwrap_or(&b);
    let button = match b {
        "left" => 1,
        "middle" => 2,
        "right" => 3,
        "scrollup" => 4,
        "scrolldown" => 5,
        n => n.parse::<u8>().map_err(|_| format!("unknown button '{b}' in '{spec}'"))?,
    };
    Ok((mods, button))
}

/// Server keyboard mapping snapshot.
#[derive(Default)]
pub struct Keymap {
    pub min_keycode: u8,
    pub per: usize,
    pub syms: Vec<u32>,
}

impl Keymap {
    pub fn keycodes_for(&self, sym: u32) -> Vec<u8> {
        if self.per == 0 {
            return vec![];
        }
        let mut out = vec![];
        for (i, chunk) in self.syms.chunks(self.per).enumerate() {
            // Only consider the first two levels (plain and shifted).
            if chunk.iter().take(2).any(|&s| s == sym) {
                out.push(self.min_keycode.wrapping_add(i as u8));
            }
        }
        out
    }

    pub fn keysym(&self, code: u8, level: usize) -> u32 {
        if self.per == 0 || code < self.min_keycode {
            return 0;
        }
        let base = (code - self.min_keycode) as usize * self.per;
        let get = |l: usize| self.syms.get(base + l).copied().unwrap_or(0);
        let s = get(level.min(self.per - 1));
        if s == 0 { get(0) } else { s }
    }
}

pub fn clean_state(state: KeyButMask, numlock: u16) -> u16 {
    u16::from(state) & !(numlock | LOCK) & ALL_MODS
}

pub fn modmask(m: u16) -> ModMask {
    ModMask::from(m)
}

/// Converts a keysym to the character it types, if any.
pub fn keysym_to_char(sym: u32) -> Option<char> {
    match sym {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym),
        // Unicode keysyms
        0x0100_0000..=0x0110_ffff => char::from_u32(sym - 0x0100_0000),
        _ => None,
    }
}
