//! Optional vehicle feedback for the supported build. Vehicle classification,
//! offsets and throttle rule adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//! The Mac reads the vehicle state on the producer thread. Only the controller
//! receives an effect from the notch. The separately opted-in road speed
//! controller is in vehicle_limiter.rs.

#[path = "vehicle_brake.rs"]
mod brake;

#[path = "vehicle_limiter.rs"]
mod limiter;

// Match Cross in the standalone R2 comparison on both triggers.
#[cfg(windows)]
const NOTCH_STRENGTH: u16 = u16::MAX / 5;

#[derive(Clone, Copy)]
struct Vehicle {
    id: u32,
    class: u8,
    allowed: bool,
    geared: bool,
}

#[derive(Default)]
struct Notch {
    vehicle: Option<(u64, u32)>,
    recorded: Option<f32>,
}

impl Notch {
    fn active(&mut self, connection: u64, throttle: f32, vehicle: Option<Vehicle>) -> bool {
        let Some(v) = vehicle.filter(|v| {
            v.allowed && v.class != 8 && connection != 0 && (0.0..=1.0).contains(&throttle)
        }) else {
            *self = Self::default();
            return false;
        };
        if self.vehicle != Some((connection, v.id)) {
            self.vehicle = Some((connection, v.id));
            self.recorded = None;
        }
        if (9..=11).contains(&v.class) {
            return true;
        }
        if v.geared {
            self.recorded = Some(throttle);
            return true;
        }
        if self
            .recorded
            .is_some_and(|t| t - 0.1 < throttle && throttle < t + 0.1)
        {
            return true;
        }
        self.recorded = None;
        false
    }
}

fn requested(notch: bool, native: bool, feedback: bool, host: bool) -> bool {
    notch && native && feedback && host
}

#[cfg(windows)]
pub(super) use title::install;

#[cfg(windows)]
mod title {
    use super::{NOTCH_STRENGTH, Notch, Vehicle, brake};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use winmac_gpu::dualsense;
    use winmac_loader::LoadedImage;

    type Producer = extern "system" fn(usize, usize) -> u8;
    type Lookup = extern "system" fn(u32) -> usize;
    type Gate = extern "system" fn(u32, u64, u8) -> u8;

    struct Title {
        original: Producer,
        vehicle: Lookup,
        gate: Gate,
        flags: Lookup,
        gears: Lookup,
        state: Mutex<Notch>,
    }
    static TITLE: OnceLock<Title> = OnceLock::new();

    impl Title {
        // SAFETY: only called from the matching build's producer, with its
        // live player. Read fields on this thread and retain only scalars.
        unsafe fn current(&self, player: usize) -> Option<Vehicle> {
            if player == 0 {
                return None;
            }
            // SAFETY: offsets are those of the checked supported
            // player, vehicle holder, vehicle and optional components.
            unsafe {
                let player_id = ((player + 156) as *const u32).read_unaligned();
                let holder = (self.vehicle)(player_id);
                if holder == 0 || *((holder + 16) as *const u8) & 0x20 == 0 {
                    return None;
                }
                let vehicle = ((holder + 2200) as *const usize).read_unaligned();
                if vehicle == 0 {
                    return None;
                }
                let class = *((vehicle + 250) as *const u8);
                if class == 8 {
                    return None;
                }
                let id = ((vehicle + 156) as *const u32).read_unaligned();
                if (self.gate)(player_id, u64::from(id), class) == 0 {
                    return None;
                }
                let flags = (self.flags)(id);
                let allowed = flags == 0 || *((flags + 0x14d) as *const u8) != 0;
                let gears = (self.gears)(id);
                let geared = gears != 0
                    && ((gears + 0x5d0) as *const u16).read_unaligned() != u16::MAX
                    && ((gears + 0x5d8) as *const u16).read_unaligned() != u16::MAX;
                Some(Vehicle {
                    id,
                    class,
                    allowed,
                    geared,
                })
            }
        }
    }

    extern "system" fn producer(owner: usize, player: usize) -> u8 {
        let Some(title) = TITLE.get() else { return 0 };
        let result = (title.original)(owner, player);
        let Some(pad) = dualsense::vehicle_pad() else {
            *title.state.lock().unwrap_or_else(PoisonError::into_inner) = Notch::default();
            return result;
        };
        let vehicle = if owner == 0 {
            None
        } else {
            // SAFETY: the original producer just ran with this player on this
            // thread. No lock is held across calls to the title or the bridge.
            unsafe { title.current(player) }
        };
        let active = title
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active(pad.connection, pad.triggers[1] as f32, vehicle);
        // Braking doesn't require the throttle stop to be active. Scope a
        // title effect to this vehicle so it cannot carry over to another.
        let car = vehicle
            .filter(|v| v.allowed && (brake::installed() || dualsense::Observer::Limiter.ready()))
            .map(|v| v.id);
        dualsense::vehicle_notch(&pad, if active { NOTCH_STRENGTH } else { 0 }, car);
        result
    }

    const CALL: u32 = 0xd1_ab6a;
    const ORIGINAL: u32 = 0xd1_b510;

    /// # Safety
    /// `image` is the mapped title. No title thread may run
    /// during installation. The image remains loaded throughout play.
    pub(crate) unsafe fn install(image: &LoadedImage) {
        let flag = |name: &str| std::env::var(name).ok();
        let opt_in = flag("WINMAC_DUALSENSE_NOTCH").as_deref() == Some("1");
        if !super::requested(
            opt_in,
            flag("WINMAC_DUALSENSE").as_deref() == Some("1"),
            flag("WINMAC_DUALSENSE_FEEDBACK").as_deref() != Some("0"),
            flag("WINMAC_HOST_PADS").as_deref() != Some("0"),
        ) {
            if opt_in {
                println!(
                    "DualSense      vehicle R2 off (requires native pad feedback)"
                );
            }
            return;
        }
        // SAFETY: startup conditions above; place() compares the call first.
        match unsafe { place(image) } {
            Ok(()) => {
                dualsense::Observer::Vehicle.installed();
                println!("DualSense      vehicle R2 observer installed");
                if flag("WINMAC_DUALSENSE_SPEED_LIMITER").as_deref() == Some("1") {
                    let trace = flag("WINMAC_DUALSENSE_TRACE").as_deref() == Some("1");
                    // SAFETY: same verified image and startup phase as place().
                    match unsafe { super::limiter::install(image, trace) } {
                        Ok(()) => {
                            dualsense::Observer::Limiter.installed();
                            println!("DualSense      adaptive speed limiter installed (enabled={} trace={trace})",
                                dualsense::limiter_enabled());
                        }
                        Err(e) => println!("DualSense      speed limiter unavailable ({e})"),
                    }
                }
                let brakes = flag("WINMAC_DUALSENSE_BRAKE").as_deref() == Some("1");
                let expanded = flag("WINMAC_DUALSENSE_EFFECTS").as_deref() == Some("1");
                if brakes || expanded {
                    let trace = flag("WINMAC_DUALSENSE_TRACE").as_deref() == Some("1");
                    // SAFETY: same verified image and pre-launch phase as place().
                    match unsafe { brake::install(image, trace, expanded, brakes) } {
                        Ok(()) => {
                            if expanded {
                                dualsense::Observer::Effects.installed();
                            }
                            println!("DualSense      title effects installed (brakes={brakes} expanded={expanded})");
                        }
                        Err(e) => println!("DualSense      title effects unavailable ({e})"),
                    }
                }
            }
            Err(e) => println!("DualSense      vehicle R2 unavailable ({e})"),
        }
    }

    unsafe fn place(image: &LoadedImage) -> anyhow::Result<()> {
        let call = image.code_address(CALL)?;
        image.code_address(CALL + 4)?;
        // SAFETY: each routine's signature is specific to the checked build.
        // Require every routine to be in a code section before changing a call.
        let title = unsafe {
            Title {
                original: std::mem::transmute::<usize, Producer>(image.code_address(ORIGINAL)?),
                vehicle: std::mem::transmute::<usize, Lookup>(image.code_address(0x4dd_7540)?),
                gate: std::mem::transmute::<usize, Gate>(image.code_address(0xd1_bab0)?),
                flags: std::mem::transmute::<usize, Lookup>(image.code_address(0x4ec_2d10)?),
                gears: std::mem::transmute::<usize, Lookup>(image.code_address(0x4e2_4670)?),
                state: Mutex::default(),
            }
        };
        anyhow::ensure!(TITLE.set(title).is_ok(), "already installed");
        let [a, b, c, d] = (ORIGINAL - (CALL + 5)).to_le_bytes();
        // SAFETY: WinMac validates the original call before redirecting it.
        // Same arguments, return value and lifetime as the original function.
        unsafe {
            winmac_loader::call_site(call, &[0xe8, a, b, c, d], producer as *const () as usize)?;
        }
        Ok(())
    }

    #[test]
    fn vehicle_notch_reads_the_producer_records_and_obeys_the_gate() {
        // Exercise the Windows ABI and field reads with owned records, without a title.
        thread_local! {
            static HOLDER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        extern "system" fn original(_: usize, _: usize) -> u8 {
            0
        }
        extern "system" fn vehicle(player: u32) -> usize {
            if player == 42 { HOLDER.get() } else { 0 }
        }
        extern "system" fn gate(player: u32, id: u64, class: u8) -> u8 {
            (player == 42 && id == 17 && class == 3).into()
        }
        extern "system" fn missing(_: u32) -> usize {
            0
        }
        extern "system" fn component(id: u32) -> usize {
            static DATA: [u8; 0x5da] = [0; 0x5da];
            if id == 17 { DATA.as_ptr() as usize } else { 0 }
        }
        let mut title = Title {
            original,
            vehicle,
            gate,
            flags: missing,
            gears: component,
            state: Mutex::default(),
        };
        let mut player = [0u8; 160];
        player[156..].copy_from_slice(&42u32.to_le_bytes());
        let read = |title: &Title, present: bool, class: u8| {
            let mut car = [0u8; 251];
            car[156..160].copy_from_slice(&17u32.to_le_bytes());
            car[250] = class;
            let mut holder = [0u8; 2208];
            holder[16] = if present { 0x20 } else { 0 };
            holder[2200..].copy_from_slice(&(car.as_ptr() as usize).to_le_bytes());
            HOLDER.set(holder.as_ptr() as usize);
            // SAFETY: both records and the player live for the entire call.
            let result = unsafe { title.current(player.as_ptr() as usize) };
            HOLDER.set(0);
            result
        };
        assert!(read(&title, false, 3).is_none());
        assert!(read(&title, true, 4).is_none());
        let car = read(&title, true, 3).unwrap();
        assert_eq!((car.id, car.class), (17, 3));
        assert!(car.allowed && car.geared);
        title.flags = component;
        title.gears = missing;
        let blocked = read(&title, true, 3).unwrap();
        assert!(!blocked.allowed && !blocked.geared);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn car() -> Vehicle {
        Vehicle {
            id: 3,
            class: 0,
            allowed: true,
            geared: true,
        }
    }

    #[test]
    fn vehicle_notch_requires_native_feedback() {
        assert!(requested(true, true, true, true));
        assert!(!requested(false, true, true, true));
        assert!(!requested(true, false, true, true));
        assert!(!requested(true, true, false, true));
        assert!(!requested(true, true, true, false));
    }

    #[test]
    fn vehicle_notch_tracks_only_valid_vehicles() {
        let mut n = Notch::default();
        assert!(!n.active(0, 0.6, Some(car())));
        assert!(!n.active(1, f32::NAN, Some(car())));
        assert!(!n.active(1, 0.6, Some(Vehicle { class: 8, ..car() })));
        assert!(!n.active(
            1,
            0.6,
            Some(Vehicle {
                allowed: false,
                ..car()
            })
        ));
        for class in 9..=11 {
            assert!(n.active(
                1,
                0.0,
                Some(Vehicle {
                    class,
                    geared: false,
                    ..car()
                })
            ));
        }
        assert!(!n.active(1, 0.0, None));
    }

    #[test]
    fn vehicle_notch_drops_at_either_boundary_or_a_change_of_pad_or_car() {
        let mut n = Notch::default();
        let hold = Vehicle {
            geared: false,
            ..car()
        };
        for end in [0.4_f32 - 0.1, 0.4_f32 + 0.1] {
            assert!(n.active(1, 0.4, Some(car())));
            assert!(n.active(1, 0.401, Some(hold)));
            assert!(!n.active(1, end, Some(hold)));
            assert!(!n.active(1, 0.4, Some(hold)));
        }
        assert!(n.active(1, 0.4, Some(car())));
        assert!(!n.active(2, 0.4, Some(hold)));
        assert!(n.active(2, 0.4, Some(car())));
        assert!(!n.active(2, 0.4, Some(Vehicle { id: 4, ..hold })));
        assert!(n.active(2, 0.4, Some(car())));
        assert!(!n.active(2, 0.4, None));
        assert!(!n.active(2, 0.4, Some(hold)));
    }
}
