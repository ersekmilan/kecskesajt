//! The layer's own options the settings file and the menu over the game
//! offer (`crate::settings`): the native Metal backend's picture options
//! and input controls. Each left at default is as its environment variable
//! says, which the launcher sets (`WINMAC_FIDELITYFX_METALFX`,
//! `WINMAC_METALFX_FG`, `WINMAC_METALFX_FG_CLEAN`,
//! `WINMAC_METAL_PRESENT_FILTER`, `WINMAC_METAL_FPS_OVERLAY`,
//! `WINMAC_MOUSE_SENS`). None of them is a setting of the title's.

use winmac_gpu::dualsense::Control as Feedback;

/// What an option sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Which scaler answers the title's FidelityFX upscaler on the native
    /// Metal backend (`crate::modules::fidelityfx`): 0 MetalFX temporal,
    /// 1 MetalFX spatial, 2 bilinear.
    Upscaler,
    /// MetalFX frame interpolation at the present (`winmac_gpu::live`):
    /// 0 off, 1 a picture made between every two of the title's.
    FrameGeneration,
    /// Frame interpolation's motion vectors mended (`winmac_gpu::live`):
    /// 0 off, 1 on.
    FrameGenerationClean,
    /// How the title's output is scaled to the window (`winmac_gpu::live`):
    /// 0 nearest, 1 linear, 2 MetalFX spatial.
    PresentFilter,
    /// The frame-rate counter in the window's corner (`winmac_gpu::live`):
    /// 0 off, 1 on.
    FrameCounter,
    /// The title's own frame-rate limit (its settings block, `video.frameRateLimit`): frames a second,
    /// from which the title makes its frame interval and its game clock's least step.
    FrameRate,
    /// How far world detail is drawn, as a part of the title's own distance (`crate::population::ask_detail`).
    DetailDistance,
    /// First-person camera view (`crate::firstperson`): 0 off, 1 on (also toggled with F7).
    FirstPerson,
    /// First-person horizontal FOV in degrees (70..=120, 0 = title default).
    FirstPersonFov,
    /// Post-processing screen effects (next-launch shader strips or code patches).
    ScreenEffect(ScreenEffect),
    /// Title motion blur settings (`frame_settings_mgr_apply` / `needs_update`).
    MotionBlur(MotionBlur),
    /// One of the mouse controls (`crate::modules::gameinput`, its
    /// `controls`; the Controls page).
    Control(Control),
    /// Physical gamepad stick radial sensitivity (percent / 100.0).
    StickSensitivity(Stick),
    /// Physical gamepad stick response curve (0 linear, 1 quadratic).
    StickCurve(Stick),
    /// Options for the native Apple GameController route.
    DualSense(Feedback),
    TestSpeaker,
}

/// Which physical thumbstick a response curve setting applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stick {
    Left,
    Right,
}

/// The controls the Controls page sets (`crate::modules::gameinput`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// The mouse look's speed (`WINMAC_MOUSE_SENS`).
    MouseSpeed,
    /// The look's speed while aiming, over the mouse look's (`controls.ini` `ads_sensitivity`).
    AimSpeed,
    /// `controls.ini` `invert_y`.
    InvertY,
    /// The scroll wheel zooms while aiming (`controls.ini` `scroll_zoom`).
    ScrollZoom,
    /// `controls.ini` `wheel_invert`.
    WheelInvert,
    /// `controls.ini` `keyboard_driving`.
    KeyboardDriving,
    /// `controls.ini` `vehicle_auto_center`.
    AutoCenter,
    /// The mouse flies and I / J / K / L do nothing, or the other way (`controls.ini` `flight_mouse`).
    FlightMouse,
    /// The left button also presses the fight button with no weapon out (`controls.ini` `lmb_melee`).
    ClickFights,
}

/// Screen effects that can be disabled on next launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenEffect {
    Vignette,
    DarkEdges,
    DepthOfField,
    HeatHaze,
    AimVignette,
}

/// Title motion blur controls applied via the frame settings manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionBlur {
    Enabled,
    Limit,
    Scale,
}

/// When a changed value takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// While the title runs.
    Now,
    /// On the next launch.
    NextLaunch,
}

/// The page of the menu and the section of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The native Metal backend's picture options.
    Picture,
    /// The mouse.
    Controls,
    DualSense,
}

/// One value offered: its text in the file and the menu, and the number
/// stored (as its [`Target`] says).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    pub text: &'static str,
    pub value: f64,
}

/// One option of the file and the menu.
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    /// The file's key.
    pub key: &'static str,
    pub page: Page,
    pub label: &'static str,
    /// What it does, in one line.
    pub about: &'static str,
    pub target: Target,
    pub choices: &'static [Choice],
    pub when: When,
}

const fn c(text: &'static str, value: f64) -> Choice {
    Choice { text, value }
}

const SWITCH: &[Choice] = &[c("off", 0.0), c("on", 1.0)];
const STICK_SENSITIVITY: &[Choice] = &[
    c("25%", 0.25), c("50%", 0.5), c("75%", 0.75), c("100%", 1.0),
    c("125%", 1.25), c("150%", 1.5), c("200%", 2.0),
];
const STICK_CURVE: &[Choice] = &[c("linear", 0.0), c("quadratic", 1.0)];
const STRENGTH: &[Choice] = &[
    c("off", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("5", 5.0),
    c("6", 6.0), c("7", 7.0), c("8", 8.0), c("9", 9.0), c("10", 10.0),
];

/// Every option, in the file's and the menu's order.
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "upscaler",
        page: Page::Picture,
        label: "Upscaler (MetalFX)",
        about: "What stands in for the title's FidelityFX upscaler: MetalFX temporal (sharpest, and what frame generation needs), MetalFX spatial, or bilinear.",
        target: Target::Upscaler,
        choices: &[c("temporal", 0.0), c("spatial", 1.0), c("bilinear", 2.0)],
        when: When::Now,
    },
    Setting {
        key: "frame_generation",
        page: Page::Picture,
        label: "Frame generation",
        about: "MetalFX frame interpolation: a picture made between every two of the title's, so the window shows twice its rate. Needs the temporal upscaler.",
        target: Target::FrameGeneration,
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "frame_generation_cleanup",
        page: Page::Picture,
        label: "FG motion clean-up",
        about: "Frame generation gets mended motion vectors and the title's real camera: meant to lessen the flicker around moving objects.",
        target: Target::FrameGenerationClean,
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "present_filter",
        page: Page::Picture,
        label: "Window scaling",
        about: "How the title's picture is scaled to the window: nearest texel, linear, or MetalFX spatial (only where the window is larger than the picture).",
        target: Target::PresentFilter,
        choices: &[c("nearest", 0.0), c("linear", 1.0), c("metalfx", 2.0)],
        when: When::Now,
    },
    Setting {
        key: "frame_counter",
        page: Page::Picture,
        label: "Frame-rate counter",
        about: "The counter in the window's top left corner, all of it: the frame rate and frame time (with frame generation making frames, the rate shown, marked FG), the Mac's CPU and the program's memory, and while Metal pipelines are being built, how many are pending and done.",
        target: Target::FrameCounter,
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "frame_rate",
        page: Page::Picture,
        label: "Frame-rate limit",
        about: "The most frames a second the title makes. It is the title's own setting, so the world keeps its speed at any limit (physics, driving and animation follow it). Set it only as high as your Mac holds steadily.",
        target: Target::FrameRate,
        choices: &[
            c("20", 20.0), c("25", 25.0), c("30", 30.0), c("35", 35.0), c("40", 40.0), c("45", 45.0),
            c("50", 50.0), c("55", 55.0), c("60", 60.0), c("72", 72.0), c("90", 90.0), c("120", 120.0),
        ],
        when: When::Now,
    },
    Setting {
        key: "detail_distance",
        page: Page::Picture,
        label: "Object detail distance",
        about: "How far away buildings, trees and objects keep their detail, against the title's own distance (1). Lower shows them later and saves GPU time and memory; higher costs both.",
        target: Target::DetailDistance,
        choices: &[
            c("0.5", 0.5), c("0.6", 0.6), c("0.7", 0.7), c("0.8", 0.8), c("0.9", 0.9), c("1", 1.0), c("1.25", 1.25),
            c("1.5", 1.5),
        ],
        when: When::Now,
    },
    Setting {
        key: "first_person",
        page: Page::Picture,
        label: "First-person view",
        about: "Switches to the title's first-person camera (also toggled at any time with F7).",
        target: Target::FirstPerson,
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "first_person_fov",
        page: Page::Picture,
        label: "First-person FOV",
        about: "Horizontal 16:9 field of view in first-person mode (70 to 120 degrees); default keeps the title's own lens.",
        target: Target::FirstPersonFov,
        choices: &[
            c("70", 70.0), c("75", 75.0), c("80", 80.0), c("85", 85.0), c("90", 90.0),
            c("95", 95.0), c("100", 100.0), c("105", 105.0), c("110", 110.0), c("115", 115.0),
            c("120", 120.0),
        ],
        when: When::Now,
    },
    Setting {
        key: "vignette",
        page: Page::Picture,
        label: "Vignette",
        about: "Post-processing screen vignette. Turn off to strip from shaders on next launch.",
        target: Target::ScreenEffect(ScreenEffect::Vignette),
        choices: SWITCH,
        when: When::NextLaunch,
    },
    Setting {
        key: "dark_edges",
        page: Page::Picture,
        label: "Dark screen edges",
        about: "Dark edge gradient on composites and local exposure. Turn off to strip on next launch.",
        target: Target::ScreenEffect(ScreenEffect::DarkEdges),
        choices: SWITCH,
        when: When::NextLaunch,
    },
    Setting {
        key: "depth_of_field",
        page: Page::Picture,
        label: "Depth of field",
        about: "Post-processing depth of field blur. Turn off to strip from shaders on next launch.",
        target: Target::ScreenEffect(ScreenEffect::DepthOfField),
        choices: SWITCH,
        when: When::NextLaunch,
    },
    Setting {
        key: "heat_haze",
        page: Page::Picture,
        label: "Heat haze",
        about: "Post-processing heat distortion shimmer. Turn off to strip from shaders on next launch.",
        target: Target::ScreenEffect(ScreenEffect::HeatHaze),
        choices: SWITCH,
        when: When::NextLaunch,
    },
    Setting {
        key: "aim_vignette",
        page: Page::Picture,
        label: "Aim & speed vignette",
        about: "Darker exposure spot-meter vignette when aiming or moving fast. Takes effect on next launch.",
        target: Target::ScreenEffect(ScreenEffect::AimVignette),
        choices: SWITCH,
        when: When::NextLaunch,
    },
    Setting {
        key: "motion_blur",
        page: Page::Picture,
        label: "Motion blur",
        about: "The title's motion blur.",
        target: Target::MotionBlur(MotionBlur::Enabled),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "motion_blur_limit",
        page: Page::Picture,
        label: "Motion blur limit",
        about: "Maximum motion blur length in pixels (the title's default is 16).",
        target: Target::MotionBlur(MotionBlur::Limit),
        choices: &[c("4", 4.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("24", 24.0), c("32", 32.0)],
        when: When::Now,
    },
    Setting {
        key: "motion_blur_scale",
        page: Page::Picture,
        label: "Motion blur scale",
        about: "Strength multiplier on motion blur length (the title's default is 1).",
        target: Target::MotionBlur(MotionBlur::Scale),
        choices: &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0)],
        when: When::Now,
    },
    Setting {
        key: "mouse_speed",
        page: Page::Controls,
        label: "Mouse look speed",
        about: "How fast the camera turns with the mouse or the trackpad. The [ and ] keys step it in play.",
        target: Target::Control(Control::MouseSpeed),
        choices: &[c("0.1x", 0.1), c("0.25x", 0.25), c("0.5x", 0.5), c("0.75x", 0.75), c("1x", 1.0), c("1.25x", 1.25), c("1.5x", 1.5), c("2x", 2.0), c("3x", 3.0)],
        when: When::Now,
    },
    Setting {
        key: "aim_speed",
        page: Page::Controls,
        label: "Aim speed",
        about: "The mouse look's speed while aiming, over the mouse look speed.",
        target: Target::Control(Control::AimSpeed),
        choices: &[c("0.25x", 0.25), c("0.5x", 0.5), c("0.75x", 0.75), c("1x", 1.0), c("1.25x", 1.25), c("1.5x", 1.5)],
        when: When::Now,
    },
    Setting {
        key: "scroll_zoom",
        page: Page::Controls,
        label: "Scroll to zoom when aiming",
        about: "Holding aim, the scroll wheel zooms in and out in place of changing weapons.",
        target: Target::Control(Control::ScrollZoom),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "invert_y",
        page: Page::Controls,
        label: "Invert mouse up / down",
        about: "Mouse up looks down.",
        target: Target::Control(Control::InvertY),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "wheel_invert",
        page: Page::Controls,
        label: "Reverse scroll wheel",
        about: "The scroll wheel's two directions swapped, for zoom and for changing weapons.",
        target: Target::Control(Control::WheelInvert),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "keyboard_driving",
        page: Page::Controls,
        label: "Driving keys",
        about: "At the wheel, W / S are gas and brake and the left button shoots.",
        target: Target::Control(Control::KeyboardDriving),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "vehicle_auto_center",
        page: Page::Controls,
        label: "Vehicle camera re-centres",
        about: "Off: in a vehicle the camera stays where you left it.",
        target: Target::Control(Control::AutoCenter),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "flying",
        page: Page::Controls,
        label: "Fly the plane with",
        about: "mouse: pull it down to climb, push to dive, sideways to roll; Alt held looks around; I J K L do nothing. keys: I J K L fly and move the camera.",
        target: Target::Control(Control::FlightMouse),
        choices: &[c("keys", 0.0), c("mouse", 1.0)],
        when: When::Now,
    },
    Setting {
        key: "click_fights",
        page: Page::Controls,
        label: "Left click fights",
        about: "With no weapon out, the left button also presses X, the fight button.",
        target: Target::Control(Control::ClickFights),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "left_stick_sensitivity",
        page: Page::Controls,
        label: "Left stick sensitivity",
        about: "Radial sensitivity multiplier for the physical left thumbstick during gameplay.",
        target: Target::StickSensitivity(Stick::Left),
        choices: STICK_SENSITIVITY,
        when: When::Now,
    },
    Setting {
        key: "left_stick_curve",
        page: Page::Controls,
        label: "Left stick curve",
        about: "Response curve for the physical left thumbstick: linear or quadratic (finer control near center).",
        target: Target::StickCurve(Stick::Left),
        choices: STICK_CURVE,
        when: When::Now,
    },
    Setting {
        key: "right_stick_sensitivity",
        page: Page::Controls,
        label: "Right stick sensitivity",
        about: "Radial sensitivity multiplier for the physical right thumbstick during gameplay.",
        target: Target::StickSensitivity(Stick::Right),
        choices: STICK_SENSITIVITY,
        when: When::Now,
    },
    Setting {
        key: "right_stick_curve",
        page: Page::Controls,
        label: "Right stick curve",
        about: "Response curve for the physical right thumbstick: linear or quadratic (finer aim near center).",
        target: Target::StickCurve(Stick::Right),
        choices: STICK_CURVE,
        when: When::Now,
    },
    Setting {
        key: "dualsense_grip",
        page: Page::DualSense,
        label: "Grip vibration",
        about: "Adjust both grips from off to 10. Trigger vibration and resistance have their own settings.",
        target: Target::DualSense(Feedback::Grip),
        choices: STRENGTH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_boost",
        page: Page::DualSense,
        label: "Soft vibration boost",
        about: "Make faint grip vibrations easier to feel. Silence stays silent and full-strength impacts stay the same.",
        target: Target::DualSense(Feedback::Boost),
        choices: &[c("off", 0.0), c("light", 1.0), c("medium", 2.0), c("high", 3.0)],
        when: When::Now,
    },
    Setting {
        key: "dualsense_pulses",
        page: Page::DualSense,
        label: "Short grip pulses",
        about: "Keep brief grip vibrations that would otherwise end between controller updates.",
        target: Target::DualSense(Feedback::Pulses),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_split",
        page: Page::DualSense,
        label: "Grip routing",
        about: "Split sends low tones left and high tones right. Falls back to combined when separate grips are unavailable.",
        target: Target::DualSense(Feedback::Split),
        choices: &[c("combined", 0.0), c("split", 1.0)],
        when: When::Now,
    },
    Setting {
        key: "dualsense_trigger",
        page: Page::DualSense,
        label: "Trigger vibration",
        about: "Adjust L2 and R2 vibration from off to 10. Resistance takes priority while a vehicle stop is active.",
        target: Target::DualSense(Feedback::Trigger),
        choices: STRENGTH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_resistance",
        page: Page::DualSense,
        label: "Vehicle resistance",
        about: "Adjust the strength of the accelerator and brake stops near 70% travel.",
        target: Target::DualSense(Feedback::Resistance),
        choices: &[c("off", 0.0), c("10%", 10.0), c("15%", 15.0), c("20%", 20.0),
                   c("25%", 25.0), c("30%", 30.0), c("35%", 35.0), c("40%", 40.0)],
        when: When::Now,
    },
    Setting {
        key: "dualsense_speed_limiter",
        page: Page::DualSense,
        label: "Adaptive speed limiter",
        about: "Follow the road speed target while accelerating. Brake or squeeze R2 to 88% to override. Vehicle resistance is separate.",
        target: Target::DualSense(Feedback::Limiter),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_adaptive",
        page: Page::DualSense,
        label: "Adaptive resistance",
        about: "Strength of game trigger effects outside vehicles. Vehicle stops and trigger vibration have separate controls.",
        target: Target::DualSense(Feedback::Adaptive),
        choices: STRENGTH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_light",
        page: Page::DualSense,
        label: "Light bar",
        about: "Follow game colors, restore the system color, turn the light off or use a fixed color. Custom uses the launch RGB value.",
        target: Target::DualSense(Feedback::Light),
        choices: &[c("system", 0.0), c("game", 1.0), c("custom", 2.0), c("off", 3.0),
                   c("blue", 4.0), c("red", 5.0), c("amber", 6.0), c("white", 7.0)],
        when: When::Now,
    },
    Setting {
        key: "dualsense_audio",
        page: Page::DualSense,
        label: "USB haptics",
        about: "Trace measures haptic audio without playing it. USB replaces grip rumble on a supported wired pad. Experimental.",
        target: Target::DualSense(Feedback::Audio),
        choices: &[c("off", 0.0), c("trace", 1.0), c("USB", 2.0)],
        when: When::Now,
    },
    Setting {
        key: "dualsense_gain",
        page: Page::DualSense,
        label: "USB strength",
        about: "Lower this for gentler USB vibration. Off also mutes the controller speaker.",
        target: Target::DualSense(Feedback::Gain),
        choices: STRENGTH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_controller_speaker",
        page: Page::DualSense,
        label: "Controller speaker",
        about: "Copy supported game sounds to the wired pad. Normal speakers keep game audio. Off mutes all controller speaker sounds.",
        target: Target::DualSense(Feedback::Speaker),
        choices: SWITCH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_scanner",
        page: Page::DualSense,
        label: "Police scanner",
        about: "Dispatch plays when the game sends it. Automatic adds nearby radio during quiet periods. Off mutes only the scanner.",
        target: Target::DualSense(Feedback::Scanner),
        choices: &[c("off", 0.0), c("Dispatch", 1.0), c("Environmental radio", 2.0), c("Automatic", 3.0)],
        when: When::Now,
    },
    Setting {
        key: "dualsense_speaker_level",
        page: Page::DualSense,
        label: "Speaker volume",
        about: "Controller speaker only. Zero mutes the copy. Grip strength and the Mac volume stay unchanged.",
        target: Target::DualSense(Feedback::SpeakerLevel),
        choices: STRENGTH,
        when: When::Now,
    },
    Setting {
        key: "dualsense_touchpad",
        page: Page::DualSense,
        label: "Touchpad",
        about: "Drag the open map with one finger, pinch with two. Swipes tap the D-pad outside the map. Clicking always sends View.",
        target: Target::DualSense(Feedback::Touchpad),
        choices: &[c("click", 0.0), c("map", 1.0), c("swipes", 2.0), c("both", 3.0)],
        when: When::Now,
    },
];

// Menu only. Never include this action in the settings file.
pub(super) static TEST_SPEAKER: Setting = Setting {
    key: "",
    page: Page::DualSense,
    label: "Test speaker",
    about: "Enable Controller speaker and USB playback. Leave the pad jack empty. Press Cross or Enter for two notes even with Police scanner off.",
    target: Target::TestSpeaker,
    choices: &[],
    when: When::Now,
};
