mod app;
mod apps;
mod bar;
mod comp_proc;
mod compositor;
mod config;
mod dbus;
mod draw;
mod fullscreen;
mod gamemode;
mod glass;
mod icons;
mod input;
mod ipc;
mod keys;
mod latency;
mod layout;
mod log;
mod lua_api;
mod menu;
mod notify;
mod outputs;
mod procs;
mod scenery;
mod settings;
mod shot;
mod telemetry;
mod thumbs;
mod tray;
mod wallpaper;
mod watchdog;
mod wm;
mod world;
mod zoom;

use std::io::Read;
use std::path::PathBuf;

const HELP: &str = "\
mlcde - a light, Lua-scriptable desktop environment for X11

USAGE:
    mlcde [-c FILE]            start the window manager
    mlcde msg <lua code>       evaluate Lua in the running instance ('-' reads stdin)
    mlcde default-config       print the built-in default config
    mlcde lua-stubs            print LuaLS type stubs for the de API (editor completion)
    mlcde config-path          print where the config is looked up
    mlcde screenshot [MODE] [-o FILE] [-d SECS] [--no-save] [--no-clipboard]
                               take a screenshot in the running instance; MODE is
                               region (default: drag an area or click a window),
                               window, monitor or screen
    mlcde settings [PANEL]     open the settings window (sound, mouse, monitors,
                               keyboard, appearance, power)
    mlcde wallpapers [DIR [WxH]]
                               list the built-in wallpapers, or write them to DIR as
                               seamless PNG tiles (2560x1440 unless a size is given)
    mlcde stats                main-loop latency of the running instance
    mlcde telemetry-report [FILE]
                               compare classic vs tectonic mode from the telemetry log

OPTIONS:
    -c, --config FILE          use FILE instead of ~/.config/mlcde/init.lua
    -h, --help                 show this help
    -V, --version              show version
";

fn main() {
    let mut args = std::env::args().skip(1);
    let mut config: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return;
            }
            "-V" | "--version" => {
                println!("mlcde {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "-c" | "--config" => match args.next() {
                Some(p) => config = Some(p.into()),
                None => die("--config needs a file"),
            },
            "msg" => {
                let rest: Vec<String> = args.collect();
                let code = if rest.len() == 1 && rest[0] == "-" {
                    let mut s = String::new();
                    let _ = std::io::stdin().read_to_string(&mut s);
                    s
                } else {
                    rest.join(" ")
                };
                if code.trim().is_empty() {
                    die("msg: no code given");
                }
                match ipc::send(&code) {
                    Ok(true) => return,
                    Ok(false) => std::process::exit(1),
                    Err(e) => die(&e),
                }
            }
            "default-config" => {
                print!("{}", app::DEFAULT_CONFIG);
                return;
            }
            // internal: the GL compositor's own process (#38)
            "compositor-child" => {
                let rest: Vec<String> = args.collect();
                std::process::exit(comp_proc::child_main(&rest));
            }
            "stats" => {
                match ipc::request("return de.debug.stats_text()") {
                    Ok(out) if out.starts_with("error: ") => die(&out),
                    Ok(out) => print!("{out}"),
                    Err(e) => die(&e),
                }
                return;
            }
            "lua-stubs" => {
                print!("{}", include_str!("../lua/types/de.lua"));
                return;
            }
            "telemetry-report" => {
                match telemetry::report(args.next().map(PathBuf::from)) {
                    Ok(r) => print!("{r}"),
                    Err(e) => die(&e),
                }
                return;
            }
            "screenshot" => {
                let args: Vec<String> = args.collect();
                // a delayed capture takes that much longer to appear
                let delay = args
                    .iter()
                    .position(|a| a == "-d" || a == "--delay")
                    .and_then(|i| args.get(i + 1))
                    .and_then(|d| d.parse::<f64>().ok())
                    .filter(|d| d.is_finite() && *d > 0.0)
                    .unwrap_or(0.0)
                    .min(3600.0);
                let code = screenshot_call(args).unwrap_or_else(|e| die(&e));
                let out = ipc::request(&code).unwrap_or_else(|e| die(&e));
                if out.starts_with("error: ") {
                    eprintln!("{out}");
                    std::process::exit(1);
                }
                // The WM encodes and writes in the background: wait for the
                // file (written atomically) so `mlcde screenshot -o f && use f` works.
                if out.starts_with('/') {
                    let p = PathBuf::from(&out);
                    let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(10.0 + delay);
                    while !p.exists() && std::time::Instant::now() < until {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    if !p.exists() {
                        eprintln!("mlcde: screenshot was not written: {}", p.display());
                        std::process::exit(1);
                    }
                }
                if !out.is_empty() && out != "nil" {
                    println!("{out}");
                }
                return;
            }
            "settings" => {
                if let Err(e) = settings::run(args.next()) {
                    die(&e);
                }
                return;
            }
            "wallpapers" => {
                match scenery::export(args.next().as_deref(), args.next().as_deref()) {
                    Ok(out) => print!("{out}"),
                    Err(e) => die(&e),
                }
                return;
            }
            "config-path" => {
                println!("{}", app::config_path(config).display());
                return;
            }
            other => die(&format!("unknown argument '{other}' (see --help)")),
        }
    }
    if let Err(e) = app::run(config) {
        die(&e);
    }
}

/// Builds the `de.screenshot{...}` call for `mlcde screenshot ARGS`.
fn screenshot_call(args: Vec<String>) -> Result<String, String> {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"));
    let mut fields = vec![];
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" | "--output" | "--file" => {
                let f = it.next().ok_or("screenshot: -o needs a file")?;
                // The WM's working directory isn't ours: make the path absolute.
                let p = PathBuf::from(&f);
                let p = if p.is_absolute() || f.starts_with('~') {
                    p
                } else {
                    std::env::current_dir().map_err(|e| e.to_string())?.join(p)
                };
                fields.push(format!("file = {}", quote(&p.to_string_lossy())));
            }
            "--no-save" => fields.push("save = false".into()),
            "-d" | "--delay" => {
                let d = it.next().ok_or("screenshot: --delay needs seconds")?;
                let secs: f64 = d.parse().map_err(|_| format!("screenshot: --delay: '{d}' isn't a number"))?;
                fields.push(format!("delay = {secs}"));
            }
            "--no-clipboard" => fields.push("clipboard = false".into()),
            "--clipboard" => fields.push("clipboard = true".into()),
            m if !m.starts_with('-') => fields.push(format!("mode = {}", quote(m))),
            other => return Err(format!("screenshot: unknown option '{other}'")),
        }
    }
    Ok(format!("return de.screenshot{{ {} }}", fields.join(", ")))
}

fn die(msg: &str) -> ! {
    eprintln!("mlcde: {msg}");
    std::process::exit(1);
}
