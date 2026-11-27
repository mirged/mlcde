//! Mouse, touchpad and keyboard devices through XInput2: listing them and
//! setting their libinput properties (what `xinput set-prop` does), plus the
//! hotplug and touchpad-gesture events the core listens to.

use std::collections::HashMap;

use x11rb::protocol::xinput::{self, ConnectionExt as _, DeviceType, XIChangePropertyAux, XIGetPropertyItems};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, PropMode, Window};
use x11rb::rust_connection::RustConnection;

/// Setting name → libinput property.
pub const PROPS: &[(&str, &str)] = &[
    ("speed", "libinput Accel Speed"),
    ("accel_profile", "libinput Accel Profile Enabled"),
    ("natural_scroll", "libinput Natural Scrolling Enabled"),
    ("tap", "libinput Tapping Enabled"),
    ("left_handed", "libinput Left Handed Enabled"),
    ("middle_emulation", "libinput Middle Emulation Enabled"),
    ("disable_while_typing", "libinput Disable While Typing Enabled"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Bool(bool),
    Num(f64),
    Str(String),
}

#[derive(Clone, Debug)]
pub struct Device {
    pub id: u16,
    pub name: String,
    /// "pointer", "touchpad" or "keyboard"
    pub kind: &'static str,
    pub enabled: bool,
    pub settings: Vec<(&'static str, Val)>,
}

/// XI 2.4 support (gestures) as negotiated at startup.
#[derive(Default)]
pub struct Xi {
    pub available: bool,
    pub gestures: bool,
    atoms: HashMap<&'static str, Atom>,
}

const GESTURE_PINCH_BEGIN: u32 = 1 << 27;
const GESTURE_PINCH_UPDATE: u32 = 1 << 28;
const GESTURE_PINCH_END: u32 = 1 << 29;

impl Xi {
    /// Negotiates the XI version and selects hotplug (and pinch) events on the root.
    pub fn init(conn: &RustConnection, root: Window) -> Xi {
        let mut xi = Xi::default();
        let Some(v) = conn.xinput_xi_query_version(2, 4).ok().and_then(|c| c.reply().ok()) else { return xi };
        if v.major_version < 2 {
            return xi;
        }
        xi.available = true;
        xi.gestures = v.major_version > 2 || v.minor_version >= 4;
        let mut masks = vec![xinput::EventMask { deviceid: 0, mask: vec![xinput::XIEventMask::HIERARCHY] }];
        if xi.gestures {
            masks.push(xinput::EventMask {
                deviceid: 1,
                mask: vec![xinput::XIEventMask::from(GESTURE_PINCH_BEGIN | GESTURE_PINCH_UPDATE | GESTURE_PINCH_END)],
            });
        }
        let _ = conn.xinput_xi_select_events(root, &masks);
        for (_, p) in PROPS {
            if let Ok(Ok(r)) = conn.intern_atom(false, p.as_bytes()).map(|c| c.reply()) {
                xi.atoms.insert(p, r.atom);
            }
        }
        for extra in ["FLOAT", "libinput Accel Profiles Available", "libinput Tapping Enabled"] {
            if let Ok(Ok(r)) = conn.intern_atom(false, extra.as_bytes()).map(|c| c.reply()) {
                xi.atoms.insert(extra, r.atom);
            }
        }
        xi
    }

    fn atom(&self, prop: &str) -> Atom {
        self.atoms.get(prop).copied().unwrap_or(0)
    }

    fn get(&self, conn: &RustConnection, dev: u16, prop: &str) -> Option<(Atom, XIGetPropertyItems)> {
        let a = self.atom(prop);
        if a == 0 {
            return None;
        }
        let r = conn.xinput_xi_get_property(dev, false, a, 0u32, 0, 16).ok()?.reply().ok()?;
        (r.type_ != 0).then_some((r.type_, r.items))
    }

    fn read(&self, conn: &RustConnection, dev: u16, key: &str, prop: &str) -> Option<Val> {
        let (ty, items) = self.get(conn, dev, prop)?;
        Some(match (key, items) {
            ("speed", XIGetPropertyItems::Data32(v)) if ty == self.atom("FLOAT") => {
                Val::Num(f32::from_bits(*v.first()?) as f64)
            }
            ("accel_profile", XIGetPropertyItems::Data8(v)) => {
                Val::Str(if v.get(1) == Some(&1) { "flat" } else { "adaptive" }.to_string())
            }
            (_, XIGetPropertyItems::Data8(v)) => Val::Bool(v.first() == Some(&1)),
            _ => return None,
        })
    }

    pub fn list(&self, conn: &RustConnection) -> Vec<Device> {
        if !self.available {
            return vec![];
        }
        let Some(r) = conn.xinput_xi_query_device(0u16).ok().and_then(|c| c.reply().ok()) else { return vec![] };
        let mut out = vec![];
        for d in r.infos {
            let name = String::from_utf8_lossy(&d.name).to_string();
            let kind = match d.type_ {
                DeviceType::SLAVE_POINTER => "pointer",
                DeviceType::SLAVE_KEYBOARD => "keyboard",
                DeviceType::FLOATING_SLAVE => "pointer",
                _ => continue,
            };
            if name.contains("XTEST") {
                continue;
            }
            let mut settings = vec![];
            if kind != "keyboard" {
                for (key, prop) in PROPS {
                    if let Some(v) = self.read(conn, d.deviceid, key, prop) {
                        settings.push((*key, v));
                    }
                }
            }
            let touchpad = kind == "pointer" && settings.iter().any(|s| s.0 == "tap");
            out.push(Device {
                id: d.deviceid,
                name,
                kind: if touchpad { "touchpad" } else { kind },
                enabled: d.enabled,
                settings,
            });
        }
        out
    }

    /// Sets `key` on every pointer device called `device` (or with that id)
    /// that supports it. Returns how many devices were changed.
    pub fn set(&self, conn: &RustConnection, device: &str, key: &str, v: &Val) -> Result<usize, String> {
        let prop = PROPS.iter().find(|p| p.0 == key).map(|p| p.1).ok_or_else(|| {
            format!("unknown input setting '{key}' ({})", PROPS.iter().map(|p| p.0).collect::<Vec<_>>().join(", "))
        })?;
        let devs: Vec<Device> = self
            .list(conn)
            .into_iter()
            .filter(|d| d.kind != "keyboard" && (d.name == device || d.id.to_string() == device))
            .collect();
        if devs.is_empty() {
            return Err(format!("no pointer device '{device}'"));
        }
        let a = self.atom(prop);
        let mut n = 0;
        for d in &devs {
            let Some((ty, cur)) = self.get(conn, d.id, prop) else { continue };
            let items = match (key, v, cur) {
                ("speed", Val::Num(s), _) => XIChangePropertyAux::Data32(vec![(s.clamp(-1.0, 1.0) as f32).to_bits()]),
                ("accel_profile", Val::Str(p), XIGetPropertyItems::Data8(c)) => {
                    let mut bits = vec![0u8; c.len().max(2)];
                    match p.as_str() {
                        "adaptive" => bits[0] = 1,
                        "flat" => bits[1] = 1,
                        o => return Err(format!("accel_profile: '{o}' (adaptive|flat)")),
                    }
                    XIChangePropertyAux::Data8(bits)
                }
                (_, Val::Bool(b), XIGetPropertyItems::Data8(c)) => {
                    let mut bits = c.clone();
                    if bits.is_empty() {
                        bits.push(0);
                    }
                    bits[0] = *b as u8;
                    XIChangePropertyAux::Data8(bits)
                }
                _ => return Err(format!("{key}: wrong value type")),
            };
            let num = match &items {
                XIChangePropertyAux::Data8(v) => v.len(),
                XIChangePropertyAux::Data32(v) => v.len(),
                _ => 0,
            } as u32;
            let ty = if ty == 0 { u32::from(AtomEnum::INTEGER) } else { ty };
            conn.xinput_xi_change_property(d.id, PropMode::REPLACE, a, ty, num, &items)
                .map_err(|e| e.to_string())?
                .check()
                .map_err(|e| format!("{}: {e}", d.name))?;
            n += 1;
        }
        if n == 0 {
            return Err(format!("'{device}' has no '{key}' setting (not a libinput device?)"));
        }
        Ok(n)
    }

    pub fn device_name(&self, conn: &RustConnection, id: u16) -> Option<(String, &'static str)> {
        let r = conn.xinput_xi_query_device(id).ok()?.reply().ok()?;
        let d = r.infos.into_iter().next()?;
        let kind = if d.type_ == DeviceType::SLAVE_KEYBOARD { "keyboard" } else { "pointer" };
        Some((String::from_utf8_lossy(&d.name).to_string(), kind))
    }
}
