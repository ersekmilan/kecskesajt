//! The layer's settings: the settings file beside the saves and the menu
//! over the game that changes it (F10, [`input`]). Every option is the
//! layer's own ([`options`]): the native Metal backend's picture options
//! and input controls. None is a setting of the title's, which keeps its own.
//! A change takes effect at once and is written to the file at once.

mod file;
mod menu;
pub mod options;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use options::{MotionBlur, SETTINGS, ScreenEffect, Setting, Target};

pub use menu::{BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RIGHT, TOGGLE, UP, input, raw_keys};

/// An option's value: one of its choices, or `None`, its default (what its
/// environment variable says).
type Pick = Option<usize>;

fn launch_pick(target: Target, saved: Pick, explicit: impl Fn(&str) -> bool) -> Pick {
    match target {
        Target::FrameGeneration if explicit("WINMAC_METALFX_FG_EXPLICIT") => None,
        Target::FrameGenerationClean if explicit("WINMAC_METALFX_FG_CLEAN_EXPLICIT") => None,
        _ => saved,
    }
}

#[test]
fn explicit_frame_options_override_only_their_own_saved_choice() {
    use Target::{FrameCounter, FrameGeneration, FrameGenerationClean};
    let fg = |key: &str| key == "WINMAC_METALFX_FG_EXPLICIT";
    let clean = |key: &str| key == "WINMAC_METALFX_FG_CLEAN_EXPLICIT";
    for saved in [None, Some(0), Some(1)] {
        assert_eq!(launch_pick(FrameGeneration, saved, fg), None);
        assert_eq!(launch_pick(FrameGeneration, saved, clean), saved);
        assert_eq!(launch_pick(FrameGenerationClean, saved, clean), None);
        assert_eq!(launch_pick(FrameGenerationClean, saved, fg), saved);
        assert_eq!(launch_pick(FrameCounter, saved, |_| true), saved);
        assert_eq!(launch_pick(FrameGeneration, saved, |_| false), saved);
    }
}

struct Opt {
    def: &'static Setting,
    /// The choice for this run. None uses the launcher's value.
    wanted: Pick,
}

impl Opt {
    /// The number this run gives the layer, if any.
    fn written(&self) -> Option<f64> {
        self.wanted.map(|i| self.def.choices[i].value)
    }

    fn text(&self, pick: Pick) -> String {
        match (pick, self.def.target) {
            (_, Target::TestSpeaker) => "Play chime".to_owned(),
            (Some(i), _) => self.def.choices[i].text.to_owned(),
            (None, Target::DualSense(control)) => {
                let value = f64::from(control.launch_value());
                let choice = self.def.choices.iter().find(|c| c.value == value).expect("launch choice");
                format!("default ({})", choice.text)
            }
            _ => match launcher_value(self.def) {
                Some(value) => format!("default ({value})"),
                None => "default (launcher's)".to_owned(),
            },
        }
    }
}

/// What an option left at default is: the launcher's environment variable for it, or `controls.ini`'s value, as one
/// of the option's choices where one matches. `None` when neither says.
fn launcher_value(def: &options::Setting) -> Option<String> {
    use options::Control as C;
    let env = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let raw = match def.target {
        Target::DualSense(_) | Target::TestSpeaker | Target::StickSensitivity(_) | Target::StickCurve(_) => return None,
        Target::Upscaler => env("WINMAC_FIDELITYFX_METALFX")?,
        Target::FrameGeneration => env("WINMAC_METALFX_FG")?,
        Target::FrameGenerationClean => env("WINMAC_METALFX_FG_CLEAN")?,
        Target::PresentFilter => env("WINMAC_METAL_PRESENT_FILTER")?,
        Target::FrameCounter => env("WINMAC_METAL_FPS_OVERLAY")?,
        Target::FrameRate => env("WINMAC_FRAME_RATE")?,
        Target::DetailDistance => crate::population::draw_scale().unwrap_or(1.0).to_string(),
        Target::FirstPerson => env("WINMAC_FIRST_PERSON")?,
        Target::FirstPersonFov => env("WINMAC_FIRST_PERSON_FOV")?,
        Target::ScreenEffect(e) => env(screen_effect_env(e))?,
        Target::MotionBlur(m) => env(motion_blur_env(m))?,
        Target::Control(C::MouseSpeed) => env("WINMAC_MOUSE_SENS").unwrap_or_else(|| "1".to_owned()),
        Target::Control(control) => {
            let name = match control {
                C::AimSpeed => "ads_sensitivity",
                C::InvertY => "invert_y",
                C::ScrollZoom => "scroll_zoom",
                C::WheelInvert => "wheel_invert",
                C::KeyboardDriving => "keyboard_driving",
                C::AutoCenter => "vehicle_auto_center",
                C::FlightMouse => "flight_mouse",
                C::ClickFights => "lmb_melee",
                C::MouseSpeed => return None,
            };
            crate::modules::gameinput::controls_option(name)?.to_string()
        }
    };
    let number = raw.parse::<f64>().ok();
    let choice = def.choices.iter().find(|c| {
        c.text.eq_ignore_ascii_case(&raw) || number.is_some_and(|n| (n - c.value).abs() < 1e-4)
    });
    Some(choice.map_or(raw, |c| c.text.to_owned()))
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// Whether a panel shown is drawn in this run ([`load`]).
    drawn: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s.choices.iter().position(|c| c.text.eq_ignore_ascii_case(value)) {
        return Some(Some(i));
    }
    // Older profiles saved the single dispatch option as "on".
    if s.key == "dualsense_scanner" && value.eq_ignore_ascii_case("on") {
        return s.choices.iter().position(|c| c.value == 1.).map(Some);
    }
    let n = value.parse::<f64>().ok()?;
    s.choices.iter().position(|c| (c.value - n).abs() < 1e-4).map(Some)
}

/// The scaler the settings ask of the FidelityFX stand-in (0 MetalFX
/// temporal, 1 MetalFX spatial, 2 bilinear), or [`AS_ENVIRONMENT`]: read
/// at each of the title's upscales (`crate::modules::fidelityfx`).
static UPSCALER: AtomicU32 = AtomicU32::new(AS_ENVIRONMENT);
const AS_ENVIRONMENT: u32 = u32::MAX;

/// The scaler the settings ask for, if they ask for one: `None` leaves
/// what `WINMAC_FIDELITYFX_METALFX` says.
pub fn upscaler_asked() -> Option<u32> {
    match UPSCALER.load(Ordering::Relaxed) {
        AS_ENVIRONMENT => None,
        v => Some(v),
    }
}

/// How the FidelityFX stand-in stands, for the menu.
fn upscaler_status() -> String {
    #[cfg(windows)]
    {
        crate::modules::fidelityfx::metalfx_status()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

/// Gives the layer an option's value (`None`: its default, what the
/// option's environment variable says).
fn ours(target: Target, value: Option<f64>) {
    use winmac_gpu::live::{self, Live};
    let number = value.map(|v| v as u32);
    match target {
        Target::TestSpeaker => {}
        Target::Upscaler => UPSCALER.store(number.unwrap_or(AS_ENVIRONMENT), Ordering::Relaxed),
        Target::FrameGeneration => live::ask(Live::FrameGeneration, number),
        Target::FrameGenerationClean => live::ask(Live::FrameGenerationClean, number),
        Target::PresentFilter => live::ask(Live::PresentFilter, number),
        Target::FrameCounter => live::ask(Live::FrameCounter, number),
        Target::FrameRate => {
            let fps = number.or_else(frame_rate_env).filter(|f| (10..=240).contains(f));
            FRAME_RATE.store(fps.unwrap_or(0), Ordering::Release);
            TITLE_DIRTY.store(true, Ordering::Release);
            winmac_gpu::frame::set_cap(fps);
        }
        Target::DetailDistance => crate::population::ask_detail(value.map(|v| v as f32)),
        Target::FirstPerson => {
            let on = match number {
                Some(v) => v != 0,
                None => std::env::var("WINMAC_FIRST_PERSON")
                    .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")),
            };
            crate::firstperson::set(on);
        }
        Target::FirstPersonFov => {
            let parsed = value.or_else(|| {
                std::env::var("WINMAC_FIRST_PERSON_FOV")
                    .ok()
                    .and_then(|v| v.trim().parse::<f64>().ok())
            });
            let bits = parsed
                .filter(|&v| (70.0..=120.0).contains(&v))
                .map(|v| (v as f32).to_bits())
                .unwrap_or(0);
            FIRST_PERSON_FOV.store(bits, Ordering::Relaxed);
        }
        Target::ScreenEffect(effect) => {
            let off = number == Some(0);
            let bit = 1u8 << screen_effect_bit(effect);
            if off {
                SCREEN_EFFECTS_OFF.fetch_or(bit, Ordering::AcqRel);
            } else {
                SCREEN_EFFECTS_OFF.fetch_and(!bit, Ordering::AcqRel);
            }
            publish_postfx_strips();
        }
        Target::MotionBlur(mb) => {
            match mb {
                MotionBlur::Enabled => {
                    let encoded = match number {
                        Some(0) => 1, // off
                        Some(_) => 2, // on
                        None => 0,    // default
                    };
                    MOTION_BLUR_ENABLED.store(encoded, Ordering::Release);
                }
                MotionBlur::Limit => {
                    let bits = value.map(|v| (v as f32).to_bits()).unwrap_or(0);
                    MOTION_BLUR_LIMIT.store(bits, Ordering::Release);
                }
                MotionBlur::Scale => {
                    let bits = value.map(|v| (v as f32).to_bits()).unwrap_or(0);
                    MOTION_BLUR_SCALE.store(bits, Ordering::Release);
                }
            }
            TITLE_DIRTY.store(true, Ordering::Release);
        }
        Target::Control(control) => crate::modules::gameinput::controls::set(control, value),
        Target::StickSensitivity(stick) => {
            crate::modules::gameinput::sticks::set_sensitivity(stick, value.unwrap_or(1.0));
        }
        Target::StickCurve(stick) => {
            crate::modules::gameinput::sticks::set_quadratic(stick, number.is_some_and(|v| v != 0));
        }
        Target::DualSense(control) => {
            if std::env::var("WINMAC_DUALSENSE_FEEDBACK").as_deref() != Ok("0") {
                winmac_gpu::dualsense::ask(control, number);
            }
        }
    }
}

/// How an option stands, where it can say: a line for the menu, empty
/// with nothing to say.
fn ours_status(target: Target) -> String {
    use winmac_gpu::dualsense::{Control as Pad, Observer};
    use winmac_gpu::live::{self, Live};
    match target {
        Target::Upscaler => upscaler_status(),
        Target::FrameGeneration => match live::state(Live::FrameGeneration) {
            Some((_, false)) => "Not on this Mac: MetalFX frame interpolation needs macOS 26.".to_owned(),
            Some((1, true)) => "On: needs the temporal upscaler, and shows while the world is drawn.".to_owned(),
            Some((_, true)) => "Off.".to_owned(),
            None => String::new(),
        },
        Target::FrameGenerationClean => match live::state(Live::FrameGenerationClean) {
            Some((1, _)) => "On.".to_owned(),
            Some(_) => "Off: the title's motion vectors as they are, and a fixed camera.".to_owned(),
            None => String::new(),
        },
        Target::PresentFilter => match live::state(Live::PresentFilter) {
            Some((0, _)) => "Nearest texel.".to_owned(),
            Some((1, _)) => "Linear.".to_owned(),
            Some((_, _)) => "MetalFX spatial, where the window is larger than the picture.".to_owned(),
            None => String::new(),
        },
        Target::FrameRate => match (FRAME_RATE.load(Ordering::Acquire), TITLE_FRAME_RATE.load(Ordering::Acquire)) {
            (0, 0) => "The title's own limit.".to_owned(),
            (0, own) => format!("The title's own limit ({own})."),
            (fps, 0) => format!("{fps} frames a second (given to the title at its next settings check)."),
            (fps, own) => format!("{fps} frames a second (the title's own: {own})."),
        },
        Target::DetailDistance => "A part of the title's own distance; changes at once.".to_owned(),
        Target::FirstPerson => if crate::firstperson::on() {
            "On (press F7 to toggle).".to_owned()
        } else {
            "Off (press F7 to toggle).".to_owned()
        },
        Target::FirstPersonFov => match first_person_fov() {
            Some(deg) => format!("{deg:.0} degrees horizontal (16:9)."),
            None => "Title's own lens.".to_owned(),
        },
        Target::ScreenEffect(effect) => if screen_effect_kept(effect) {
            "Kept (takes effect on next launch).".to_owned()
        } else {
            "Stripped / disabled (takes effect on next launch).".to_owned()
        },
        Target::MotionBlur(_) => "Applied to the title's frame settings.".to_owned(),
        Target::Control(control) => crate::modules::gameinput::controls::status(control),
        Target::StickSensitivity(_) | Target::StickCurve(_) => {
            "Applies to physical gamepad sticks during gameplay (bypassed in menus).".to_owned()
        }
        Target::DualSense(Pad::Resistance) if !Observer::Vehicle.ready() => {
            if std::env::var("WINMAC_DUALSENSE_NOTCH").as_deref() == Ok("1") {
                "Adaptive triggers for driving could not start. Check the game build and session log."
            } else {
                "In the launcher, open Controls > DualSense, turn on Adaptive triggers for driving and relaunch."
            }.to_owned()
        }
        Target::DualSense(Pad::Adaptive | Pad::Light) if !Observer::Effects.ready() => {
            "Game effects are off for this launch. Fixed light colors still work.".to_owned()
        }
        Target::DualSense(Pad::Audio | Pad::Gain) if !Observer::Audio.ready() => {
            "USB haptics are off for this launch.".to_owned()
        }
        Target::DualSense(Pad::Audio | Pad::Gain) => {
            use winmac_gpu::dualsense::{UsbStatus, usb_status};
            match usb_status() {
                UsbStatus::Off => "USB haptics are off.",
                UsbStatus::Trace => "Trace only. USB playback is off.",
                UsbStatus::Muted => "USB strength is off. Using standard vibration.",
                UsbStatus::Multiple => "Connect just one DualSense. Using standard vibration.",
                UsbStatus::Unavailable => "No usable USB output. Using standard vibration.",
                UsbStatus::SilentOutput => "Standard vibration available. See DualSense > Advanced, then relaunch.",
                UsbStatus::Open => "USB output open. Waiting for haptic audio.",
                UsbStatus::Sending => "Sending haptic audio to USB channels 3 and 4.",
            }.to_owned()
        }
        Target::TestSpeaker | Target::DualSense(Pad::Speaker | Pad::Scanner | Pad::SpeakerLevel) => {
            use winmac_gpu::dualsense::{UsbStatus, usb_status};
            match winmac_gpu::dualsense::speaker_status() {
                1 => "Controller speaker is off or muted. Normal game audio stays on.",
                2 if usb_status() == UsbStatus::SilentOutput => "Game audio stays on your Mac. See DualSense > Advanced, then relaunch.",
                2 if usb_status() == UsbStatus::Trace => "Trace only. Select USB playback under USB haptics.",
                2 => "Use one wired pad, USB playback and USB strength above zero.",
                3 => "Waiting for a clear headphone jack and speaker route.",
                4 => "Wired speaker ready. Normal game audio stays on.",
                _ => "Requires the experimental speaker bridge.",
            }.to_owned()
        }
        Target::DualSense(Pad::Touchpad) if !Observer::Map.ready() => {
            "Map navigation is off for this launch. Click and swipes still work.".to_owned()
        }
        Target::DualSense(_) => String::new(),
        Target::FrameCounter => String::new(),
    }
}

/// Moves option `key` `by` choices along, as the menu would (written to the file, in effect at once); from
/// default it starts at 1x. False if there is no settings file in this run.
pub(crate) fn step(key: &str, by: isize) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let Some(o) = s.opts.iter().position(|o| o.def.key == key) else {
        return false;
    };
    let choices = s.opts[o].def.choices;
    let from = s.opts[o].wanted.or_else(|| choices.iter().position(|c| (c.value - 1.0).abs() < 1e-4)).unwrap_or(0);
    let to = from.saturating_add_signed(by).min(choices.len() - 1);
    menu::change(s, o, Some(to));
    true
}

fn read_settings(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.contains('\0') => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "settings.ini contains NUL bytes (expected UTF-8)",
        )),
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Flush a private sibling file, then check that the source has not changed
/// while writing. Never truncate a different writer's pending `.ini.new` file.
fn save(path: &Path, previous: Option<&str>, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let new = path.with_extension(format!("ini.{}.{id}.new", std::process::id()));
    let mut file = std::fs::File::create_new(&new)?;
    let result = (|| {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if read_settings(path)?.as_deref() != previous {
            return Err(std::io::Error::other("settings.ini changed while saving"));
        }
        std::fs::rename(&new, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(new);
    }
    result
}

/// A launcher edit or concurrent write can make the in-memory file stale.
/// Apply only the changed F10 choice to the latest readable text on disk.
fn save_choice(path: &Path, file: &mut file::File, def: &Setting, value: &str) -> std::io::Result<()> {
    let previous = read_settings(path)?;
    let mut pending = match &previous {
        Some(text) => file::File::parse(text),
        None => file::File::parse(&file.text()),
    };
    pending.set(def.key, value, def.page);
    save(path, previous.as_deref(), &pending.text())?;
    *file = pending;
    Ok(())
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs. `drawn` says whether this run's backend draws the menu's
/// panel (the native Metal one does, `winmac_gpu::overlay`); where none is
/// drawn the menu's key does nothing, and the file alone sets the options.
pub fn load(path: PathBuf, drawn: bool) {
    let text = match read_settings(&path) {
        Ok(Some(text)) => text,
        Ok(None) => {
            let text = file::default_text();
            match save(&path, None, &text) {
                Ok(()) => println!("settings       {} written with its defaults", path.display()),
                Err(e) => tracing::warn!("settings: {} not written ({e}), the defaults are used", path.display()),
            }
            text
        }
        Err(e) => {
            tracing::warn!("settings: {} not read ({e}), the defaults are used", path.display());
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS.iter().map(|def| Opt { def, wanted: None }).collect();
    for line in file.strays() {
        tracing::warn!("settings: {} line {line}: not a `key = value` line, ignored", path.display());
    }
    for e in file.entries() {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            // Keys of older versions (the title's own settings) are left in
            // the file and not used.
            tracing::info!("settings: {} line {}: `{}` is not an option of this version, ignored", path.display(), e.line, e.key);
            continue;
        };
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    // The launcher also supplies defaults. Only explicit switches override
    // the saved choice for this launch. Keep the file and live menu editable.
    for o in &mut opts {
        o.wanted = launch_pick(o.def.target, o.wanted, |key| std::env::var(key).as_deref() == Ok("1"));
        ours(o.def.target, o.written());
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    println!(
        "settings       {}: {}",
        path.display(),
        if set.is_empty() {
            "every option at default (the launcher's)".to_owned()
        } else {
            format!("{} of {} options set: {}", set.len(), opts.len(), set.join(", "))
        }
    );
    opts.push(Opt { def: &options::TEST_SPEAKER, wanted: None });
    *state() = Some(State { path, file, opts, menu: menu::Menu::default(), drawn });
}

#[cfg(test)]
mod persist_tests {
    use super::*;

    fn temp_settings_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("winmac-settings-test-{}-{tag}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("settings.ini")
    }

    #[test]
    fn read_settings_rejects_nul_bytes_and_handles_missing() {
        let path = temp_settings_path("nul");
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_settings(&path).unwrap(), None);

        std::fs::write(&path, b"frame_counter = on\0").unwrap();
        let err = read_settings(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_rejects_stale_previous_snapshot() {
        let path = temp_settings_path("stale");
        std::fs::write(&path, "frame_counter = on\n").unwrap();
        let err = save(&path, Some("frame_counter = off\n"), "frame_counter = default\n").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "frame_counter = on\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_choice_preserves_concurrent_disk_edits() {
        let path = temp_settings_path("merge");
        let initial = file::default_text();
        std::fs::write(&path, &initial).unwrap();
        let mut stale_in_mem = file::File::parse(&initial);

        // Simulate an external editor (e.g. WinMac.app) changing another key on disk.
        let mut disk = file::File::parse(&initial);
        let other = &SETTINGS[0];
        let target = &SETTINGS[1];
        disk.set(other.key, other.choices[0].text, other.page);
        std::fs::write(&path, disk.text()).unwrap();

        // Now save an F10 choice for `target` using the stale in-memory file.
        save_choice(&path, &mut stale_in_mem, target, target.choices[0].text).unwrap();

        let final_text = std::fs::read_to_string(&path).unwrap();
        let parsed = file::File::parse(&final_text);
        let other_val = parsed.entries().find(|e| e.key == other.key).map(|e| e.value);
        let target_val = parsed.entries().find(|e| e.key == target.key).map(|e| e.value);
        assert_eq!(other_val, Some(other.choices[0].text));
        assert_eq!(target_val, Some(target.choices[0].text));
        let _ = std::fs::remove_file(&path);
    }
}

/// First-person horizontal FOV in degrees (`f32::to_bits`), or 0 for the title's default.
static FIRST_PERSON_FOV: AtomicU32 = AtomicU32::new(0);

/// Returns the configured first-person horizontal FOV (70..=120 degrees), if set.
pub fn first_person_fov() -> Option<f32> {
    let bits = FIRST_PERSON_FOV.load(Ordering::Relaxed);
    if bits == 0 {
        std::env::var("WINMAC_FIRST_PERSON_FOV")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| (70.0..=120.0).contains(v))
    } else {
        Some(f32::from_bits(bits))
    }
}

/// Toggles first-person view (`F7`) and updates the live F10 option if loaded.
pub fn toggle_first_person() {
    let on = crate::firstperson::toggle();
    if let Some(s) = state().as_mut()
        && let Some(opt) = s.opts.iter_mut().find(|o| o.def.target == Target::FirstPerson)
    {
        opt.wanted = Some(usize::from(on));
    }
}


fn screen_effect_env(effect: ScreenEffect) -> &'static str {
    match effect {
        ScreenEffect::Vignette => "WINMAC_VIGNETTE",
        ScreenEffect::DarkEdges => "WINMAC_DARK_EDGES",
        ScreenEffect::DepthOfField => "WINMAC_DEPTH_OF_FIELD",
        ScreenEffect::HeatHaze => "WINMAC_HEAT_HAZE",
        ScreenEffect::AimVignette => "WINMAC_AIM_VIGNETTE",
    }
}

fn screen_effect_bit(effect: ScreenEffect) -> u8 {
    match effect {
        ScreenEffect::Vignette => 0,
        ScreenEffect::DarkEdges => 1,
        ScreenEffect::DepthOfField => 2,
        ScreenEffect::HeatHaze => 3,
        ScreenEffect::AimVignette => 4,
    }
}

fn motion_blur_env(mb: MotionBlur) -> &'static str {
    match mb {
        MotionBlur::Enabled => "WINMAC_MOTION_BLUR",
        MotionBlur::Limit => "WINMAC_MOTION_BLUR_LIMIT",
        MotionBlur::Scale => "WINMAC_MOTION_BLUR_SCALE",
    }
}

static SCREEN_EFFECTS_OFF: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// 0 = default (title's own), 1 = off, 2 = on.
static MOTION_BLUR_ENABLED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// f32 bits, or 0 for title default.
static MOTION_BLUR_LIMIT: AtomicU32 = AtomicU32::new(0);
/// f32 bits, or 0 for title default.
static MOTION_BLUR_SCALE: AtomicU32 = AtomicU32::new(0);
/// A setting the title keeps in its settings block changed (motion blur, frame-rate limit): written at
/// the title's next `needs_update`.
static TITLE_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The frame-rate limit asked for (frames a second), 0 for the title's own.
static FRAME_RATE: AtomicU32 = AtomicU32::new(0);
/// The title's own frame-rate limit, read before the first one of ours replaced it (0 before then).
static TITLE_FRAME_RATE: AtomicU32 = AtomicU32::new(0);
/// Offset of `video.frameRateLimit` (u32, frames a second) in the title's settings block. The title makes
/// its frame interval and its game clock's least step from it at every apply.
const FRAME_RATE_AT: usize = 0x660;

/// `WINMAC_FRAME_RATE`: a whole number of frames a second.
fn frame_rate_env() -> Option<u32> {
    std::env::var("WINMAC_FRAME_RATE").ok().and_then(|v| v.trim().parse::<u32>().ok())
}

/// Writes the frame-rate limit into the title's settings block, or puts the title's own back.
///
/// # Safety
/// `settings` must point to the title's writable settings block.
unsafe fn apply_frame_rate(settings: *mut u8) {
    // SAFETY: the caller's block; FRAME_RATE_AT + 4 is inside its 0x6F8 bytes.
    let at = unsafe { settings.add(FRAME_RATE_AT) }.cast::<u32>();
    let held = unsafe { at.read_unaligned() };
    // The title's own values are small whole rates: anything else means another layout.
    if !(1..=1000).contains(&held) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(held, "frame-rate limit: the settings block does not hold a rate where expected; left alone"));
        return;
    }
    let fps = FRAME_RATE.load(Ordering::Acquire);
    if fps != 0 {
        let _ = TITLE_FRAME_RATE.compare_exchange(0, held, Ordering::AcqRel, Ordering::Acquire);
        if held != fps {
            // SAFETY: as above.
            unsafe { at.write_unaligned(fps) };
            let own = TITLE_FRAME_RATE.load(Ordering::Acquire);
            tracing::info!(fps, was = held, title_own = own, "frame-rate limit given to the title's settings");
        }
    } else {
        let own = TITLE_FRAME_RATE.swap(0, Ordering::AcqRel);
        if own != 0 && held != own {
            // SAFETY: as above.
            unsafe { at.write_unaligned(own) };
            tracing::info!(fps = own, "frame-rate limit: the title's own put back");
        }
    }
}
static SETTINGS_MGR: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();

fn publish_postfx_strips() {
    let bits = SCREEN_EFFECTS_OFF.load(Ordering::Acquire);
    winmac_gpu::postfx::set_settings_strips(
        bits & (1 << 0) != 0,
        bits & (1 << 1) != 0,
        bits & (1 << 2) != 0,
        bits & (1 << 3) != 0,
    );
}

/// Whether `effect` should be kept (true) or stripped/disabled (false).
/// Explicit `WINMAC_*` env vars win over `settings.ini`.
pub fn screen_effect_kept(effect: ScreenEffect) -> bool {
    if let Ok(v) = std::env::var(screen_effect_env(effect))
        && !v.trim().is_empty()
    {
        return !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no");
    }
    let bit = 1u8 << screen_effect_bit(effect);
    SCREEN_EFFECTS_OFF.load(Ordering::Acquire) & bit == 0
}

/// Records the title's settings manager layout once detoured.
pub fn hook_manager(current_at: usize, pending_flag_at: usize) {
    let _ = SETTINGS_MGR.set((current_at, pending_flag_at));
}

/// Applies configured motion blur and frame-rate limit overrides into the title's 0x6F8-byte settings block.
///
/// # Safety
/// `settings` must point to the title's writable settings block on the applying thread.
pub unsafe fn applying(settings: *mut u8) {
    if settings.is_null() {
        return;
    }
    // SAFETY: the caller's block.
    unsafe { apply_frame_rate(settings) };
    // SAFETY: the caller's block.
    unsafe { crate::title_fields::applying(settings) };
    let enabled = match MOTION_BLUR_ENABLED.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => std::env::var("WINMAC_MOTION_BLUR").ok().and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(false),
            "1" | "on" | "true" | "yes" => Some(true),
            _ => None,
        }),
    };
    if let Some(on) = enabled {
        // SAFETY: offset 0x56C is `advancedGraphics.motionBlur` (bool).
        unsafe { settings.add(0x56C).write_unaligned(u8::from(on)) };
    }
    let limit = match MOTION_BLUR_LIMIT.load(Ordering::Acquire) {
        0 => std::env::var("WINMAC_MOTION_BLUR_LIMIT").ok().and_then(|v| v.trim().parse::<f32>().ok()),
        bits => Some(f32::from_bits(bits)),
    };
    if let Some(v) = limit {
        // SAFETY: offset 0x570 is `advancedGraphics.motionBlurLimit` (f32).
        unsafe { (settings.add(0x570) as *mut f32).write_unaligned(v) };
    }
    let scale = match MOTION_BLUR_SCALE.load(Ordering::Acquire) {
        0 => std::env::var("WINMAC_MOTION_BLUR_SCALE").ok().and_then(|v| v.trim().parse::<f32>().ok()),
        bits => Some(f32::from_bits(bits)),
    };
    if let Some(v) = scale {
        // SAFETY: offset 0x574 is `advancedGraphics.motionBlurScale` (f32).
        unsafe { (settings.add(0x574) as *mut f32).write_unaligned(v) };
    }
}

/// Called from `frame_settings_mgr_needs_update(manager)`: if live motion blur or
/// frame-rate limit settings changed, writes them into the manager's current block and marks an
/// update pending.
///
/// # Safety
/// `manager` must be a valid pointer to the title's frame settings manager.
pub unsafe fn asking(manager: usize) {
    if manager == 0 || !TITLE_DIRTY.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(&(current_at, pending_flag_at)) = SETTINGS_MGR.get() else {
        return;
    };
    // SAFETY: `manager + current_at` is the live settings block, `pending_flag_at` triggers re-apply.
    unsafe {
        applying((manager + current_at) as *mut u8);
        ((manager + pending_flag_at) as *mut u8).write_unaligned(1);
    }
}
