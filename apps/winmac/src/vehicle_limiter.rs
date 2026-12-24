//! Optional adaptive speed limiter for the supported Series build's driving routine.
//! ABI, call sites and control flow adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//! The title owns the
//! road target, pedal calculation and re-arm timer. WinMac additionally
//! requires a foreground DualSense accelerating in the same vehicle.

#![cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Gate {
    Normal = 0,
    Held = 1,
    Rearming = 2,
    Coasting = 3,
}

fn decide(accel: f32, brake: f32, [l2, r2]: [f64; 2], timer: u32) -> Gate {
    // Brake and kickdown take priority even if the title and pad samples
    // disagree for a frame. Invalid readings also use the original path.
    if !(0.0..0.88).contains(&accel)
        || brake != 0.0
        || !(0.0..=0.01).contains(&l2)
        || !(0.0..0.88).contains(&r2)
    {
        Gate::Normal
    } else if accel > 0.0 && r2 <= 0.05 {
        // Another input owns the throttle. Keep the title's timestamp write.
        Gate::Normal
    } else if accel == 0.0 {
        // Leave gas and brake alone. Skip the timestamp write so an existing
        // override can expire normally, and a simple lift adds no new delay.
        Gate::Coasting
    } else if timer != 0 {
        Gate::Rearming
    } else {
        Gate::Held
    }
}

fn gas(accel: f32, requested: f32, bounded: bool) -> f32 {
    if bounded && accel < requested {
        accel
    } else {
        requested
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) use title::install;

#[cfg(all(windows, not(target_arch = "x86_64")))]
pub(super) unsafe fn install(_image: &winmac_loader::LoadedImage, _trace: bool) -> anyhow::Result<()> {
    anyhow::bail!("vehicle speed limiter requires x86_64 guest thunks")
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod title {
    use super::{Gate, decide, gas};
    use std::sync::{
        OnceLock,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    };
    use winmac_gpu::dualsense;
    use winmac_loader::LoadedImage;

    const SITE: u32 = 0x381_fee6;
    const LOOKUP: u32 = 0x4fa_7490;
    const AFTER: u32 = SITE + 14;
    const UPDATE: u32 = 0x2e1_6180;
    const RESUME: u32 = 0x381_ff77;
    const STAMP: [u8; 9] = [0x48, 0x89, 0xf9, 0x89, 0xae, 0x14, 0x01, 0, 0];

    type Component = extern "system" fn(u32) -> usize;
    type Flag = extern "system" fn(usize, u32, u8);
    type Update = extern "system" fn(usize);
    type Driver = extern "system" fn(usize, u8) -> u8;
    type Vehicle = extern "system" fn(u32, u8) -> u8;

    struct Hooks {
        component: Component,
        flag: Flag,
        update: Update,
        driver: Driver,
        vehicle: Vehicle,
        trace: bool,
    }

    static HOOKS: OnceLock<Hooks> = OnceLock::new();
    static LOOKUP_AT: AtomicUsize = AtomicUsize::new(0);
    static RESUME_AT: AtomicUsize = AtomicUsize::new(0);
    static PAST_STAMP_AT: AtomicUsize = AtomicUsize::new(0);

    // The register snapshot is on the calling thread's stack only.
    #[repr(C)]
    struct Frame {
        gas: *mut f32,
        brake: *mut f32,
        out: *mut f32,
        accelerate: f32,
        braking: f32,
    }

    fn direct_call(from: u32, to: u32) -> [u8; 5] {
        let [a, b, c, d] = to.wrapping_sub(from + 5).to_le_bytes();
        [0xe8, a, b, c, d]
    }

    /// # Safety
    /// Only during startup, after the vehicle observer has verified its call site.
    pub(crate) unsafe fn install(image: &LoadedImage, trace: bool) -> anyhow::Result<()> {
        let site = image.code_address(SITE)?;
        let after = image.code_address(AFTER)?;
        let resume = image.code_address(RESUME)?;
        for offset in SITE..AFTER + 5 {
            image.code_address(offset)?;
        }
        let call = direct_call(SITE, LOOKUP);
        // SAFETY: all 19 bytes are mapped code, before any guest thread starts.
        let code = unsafe { std::slice::from_raw_parts(site as *const u8, 19) };
        anyhow::ensure!(
            code[..5] == call && code[5..14] == STAMP && code[14..] == direct_call(AFTER, UPDATE),
            "unexpected driving controls sequence"
        );
        // SAFETY: fixed ABI for this exact image, all destinations checked as code.
        let hooks = unsafe {
            Hooks {
                component: std::mem::transmute::<usize, Component>(image.code_address(0x505_72a0)?),
                flag: std::mem::transmute::<usize, Flag>(image.code_address(0x1a7_b4d0)?),
                update: std::mem::transmute::<usize, Update>(image.code_address(UPDATE)?),
                driver: std::mem::transmute::<usize, Driver>(image.code_address(0x4fe_3840)?),
                vehicle: std::mem::transmute::<usize, Vehicle>(image.code_address(0x4eb_36c0)?),
                trace,
            }
        };
        let lookup = image.code_address(LOOKUP)?;
        anyhow::ensure!(HOOKS.set(hooks).is_ok(), "limiter already installed");
        LOOKUP_AT.store(lookup, Ordering::Release);
        RESUME_AT.store(resume, Ordering::Release);
        PAST_STAMP_AT.store(after, Ordering::Release);
        // SAFETY: the original call and both continuations are verified above.
        unsafe {
            winmac_loader::call_site(site, &call, stub as *const () as usize)?;
        }
        Ok(())
    }

    /// At the call: the state (rsi), the controls (rdi), the gas, brake and
    /// output slots (r15, r14, rbx) and the accelerate and brake values (xmm7,
    /// xmm6) go to [`gate`]. A frame that failed returns to the routine, as the
    /// call would. Held resumes at the speed cap. Both Rearming and Coasting
    /// (values above 1) skip only the timestamp write and run the original
    /// controls update with the controls in rcx.
    #[unsafe(naked)]
    extern "system" fn stub() {
        core::arch::naked_asm!(
            // Call the original first, with all incoming argument registers
            // untouched and 32 bytes of Windows shadow space. The next title
            // instruction overwrites rcx and never consumes the result.
            "sub rsp, 0x48",
            "call qword ptr [rip + {lookup}]",
            "mov [rsp + 0x20], r15",
            "mov [rsp + 0x28], r14",
            "mov [rsp + 0x30], rbx",
            "movss [rsp + 0x38], xmm7",
            "movss [rsp + 0x3c], xmm6",
            "mov rcx, rsi",
            "mov rdx, rdi",
            "lea r8, [rsp + 0x20]",
            "call {gate}",
            "add rsp, 0x48",
            "cmp al, 1",
            "je 2f",
            "ja 3f",
            "ret",
            "2:",
            "add rsp, 8",
            "jmp qword ptr [rip + {resume}]",
            "3:",
            "add rsp, 8",
            "mov rcx, rdi",
            "jmp qword ptr [rip + {past_stamp}]",
            lookup = sym LOOKUP_AT,
            gate = sym gate,
            resume = sym RESUME_AT,
            past_stamp = sym PAST_STAMP_AT,
        )
    }

    // Report transitions and changes in the road target without per-frame output.
    fn report(mode: Gate, target: f32) {
        static LAST: AtomicU32 = AtomicU32::new(u32::MAX);
        let valid = target > 0.0 && target <= 60.0;
        let tenth = if valid {
            (target * 10.).round() as u32
        } else {
            0
        };
        let key = (tenth << 2) | mode as u32;
        if LAST.swap(key, Ordering::Relaxed) != key {
            tracing::info!(?mode, target_mps = ?valid.then_some(target), "DualSense speed limiter");
        }
    }

    extern "system" fn gate(state: usize, controls: usize, frame: *const Frame) -> u8 {
        let Some(hooks) = HOOKS.get() else {
            return Gate::Normal as u8;
        };
        let mut result = (Gate::Normal, 0.);
        if dualsense::limiter_enabled()
            && state != 0
            && controls != 0
            && let Some(pad) = dualsense::vehicle_pad()
            && let Some(id) = pad.vehicle_id()
        {
            // SAFETY: stub supplies the current frame and this thread's live driving records.
            result = unsafe { hooks.drive(state, controls, &*frame, id, pad.triggers) };
        }
        if hooks.trace {
            report(result.0, result.1);
        }
        result.0 as u8
    }

    impl Hooks {
        // SAFETY: only from gate. No game pointers survive this call.
        unsafe fn drive(
            &self,
            state: usize,
            controls: usize,
            frame: &Frame,
            id: u32,
            axes: [f64; 2],
        ) -> (Gate, f32) {
            let normal = (Gate::Normal, 0.);
            if frame.gas.is_null() || frame.brake.is_null() || frame.out.is_null() {
                return normal;
            }
            // SAFETY: records belong to the verified driving routine for this frame.
            unsafe {
                let driving = *((state + 8) as *const usize);
                if driving == 0
                    || *((driving + 0x14d) as *const u8) != 1
                    || *((state + 0x28) as *const u8) != 0
                {
                    return normal;
                }
                let car = *((driving + 8) as *const usize) & !0xf;
                if car == 0 || *((car + 0x9c) as *const u32) != id {
                    return normal;
                }
                let slot = (self.component)(id);
                if slot != 0 && *((slot + 0x12) as *const u8) & 0x10 != 0 {
                    return normal;
                }
                let mode = decide(
                    frame.accelerate,
                    frame.braking,
                    axes,
                    *((state + 0x114) as *const u32),
                );
                if mode != Gate::Held {
                    return (mode, 0.);
                }
                // Run the title's own update exactly once. The stub resumes after
                // its normal output block. The title still computes the speed cap.
                // The title's setter also updates derived flags. Borrow only
                // this bit, for this call, without assuming a later frame or
                // clearing a request that was already present.
                const LIMIT: u32 = 0x20;
                let flags = (controls + 0x204) as *const u32;
                let owned = *flags & LIMIT == 0;
                if owned {
                    (self.flag)(controls, LIMIT, 1);
                }
                (self.update)(controls);
                let target = *((controls + 0xac) as *const f32);
                if *((controls + 0x44) as *const u8) == 1 {
                    let request = *((controls + 0x38) as *const f32);
                    let flags = *((controls + 0x204) as *const u32);
                    let bounded = flags & 0x20004 == 0
                        && ((self.driver)(car, 0) == 0 || (self.vehicle)(id, 0) != 0);
                    *frame.gas = gas(frame.accelerate, request, bounded);
                    *frame.out = *frame.brake;
                }
                if owned && *flags & LIMIT != 0 {
                    (self.flag)(controls, LIMIT, 0);
                }
                (mode, target)
            }
        }
    }

    #[test]
    fn vehicle_limiter_forwards_the_original_registers_even_when_inactive() {
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn probe(a: usize, b: usize, c: usize, d: usize) -> u8 {
            SEEN.fetch_add(if [a, b, c, d] == [11, 22, 33, 44] { 1 } else { 2 }, Ordering::Relaxed);
            0
        }
        // SAFETY: the same Windows x64 call as the verified site, with a
        // simulated lookup. Without an installation gate returns Normal.
        LOOKUP_AT.store(probe as *const () as usize, Ordering::Release);
        unsafe {
            core::arch::asm!(
                "call {entry}",
                entry = sym stub,
                in("rcx") 11usize, in("rdx") 22usize, in("r8") 33usize, in("r9") 44usize,
                clobber_abi("system"),
            );
        }
        assert_eq!(SEEN.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn vehicle_limiter_updates_only_the_matching_eligible_car_once() {
        extern "system" fn component(_: u32) -> usize {
            0
        }
        extern "system" fn driver(_: usize, _: u8) -> u8 {
            0
        }
        extern "system" fn vehicle(_: u32, _: u8) -> u8 {
            0
        }
        extern "system" fn flag(c: usize, mask: u32, enable: u8) {
            // SAFETY: the fixture reserves two counters at the start of controls.
            unsafe {
                *(c as *mut u32) += 1;
                let flags = (c + 0x204) as *mut u32;
                if enable != 0 {
                    *flags |= mask;
                } else {
                    *flags &= !mask;
                }
            }
        }
        extern "system" fn update(c: usize) {
            // SAFETY: all of these fields are inside the aligned controls fixture.
            unsafe {
                *((c + 4) as *mut u32) += 1;
                *((c + 16) as *mut u32) = *((c + 0x204) as *const u32);
                *((c + 0x204) as *mut u32) |= 0x80; // unrelated change by the title
                *((c + 0x44) as *mut u8) = 1;
                // Feed the next target and simulated pedal output separately.
                *((c + 0xac) as *mut f32) = *((c + 8) as *const f32);
                *((c + 0x38) as *mut f32) = *((c + 12) as *const f32);
            }
        }
        let hooks = Hooks {
            component,
            flag,
            update,
            driver,
            vehicle,
            trace: false,
        };
        let mut state = [0u128; 20];
        let mut driving = [0u128; 22];
        let mut car = [0u128; 12];
        let mut controls = [0u128; 34];
        let s = state.as_mut_ptr() as usize;
        let d = driving.as_mut_ptr() as usize;
        let c = controls.as_mut_ptr() as usize;
        let v = car.as_mut_ptr() as usize;
        let (mut throttle, mut brake, mut out) = (0.7, 0.12, 0.);
        let frame = Frame {
            gas: &raw mut throttle,
            brake: &raw mut brake,
            out: &raw mut out,
            accelerate: 0.7,
            braking: 0.,
        };
        // SAFETY: these owned records outlive every simulated call. Each
        // pointer is naturally aligned, with a tagged car link as in the title.
        unsafe {
            *((s + 8) as *mut usize) = d;
            *((d + 8) as *mut usize) = v | 3;
            *((v + 0x9c) as *mut u32) = 42;
            let run = |id, axes| hooks.drive(s, c, &frame, id, axes);
            let r2 = [0., 0.7];
            assert_eq!(run(42, r2).0, Gate::Normal);
            *((d + 0x14d) as *mut u8) = 1;
            assert_eq!(run(43, r2).0, Gate::Normal);
            assert_eq!(run(43, [0., 0.]).0, Gate::Normal);
            assert_eq!(run(42, [0., 0.]).0, Gate::Normal);
            assert_eq!(run(42, [1., 0.]).0, Gate::Normal);
            assert_eq!(run(42, [0., 1.]).0, Gate::Normal);
            *((s + 0x114) as *mut u32) = 500;
            assert_eq!(run(42, [0., 0.]).0, Gate::Normal);
            assert_eq!(*((s + 0x114) as *const u32), 500);
            assert_eq!(run(42, r2).0, Gate::Rearming);
            assert_eq!(throttle, 0.7);
            assert_eq!(*(c as *const u64), 0);
            *((s + 0x114) as *mut u32) = 0;
            *((c + 8) as *mut f32) = 20.2;
            *((c + 12) as *mut f32) = 0.33;
            assert_eq!(run(42, r2), (Gate::Held, 20.2));
            assert_eq!(*(c as *const u32), 2); // raised and released in the same frame
            assert_eq!(*((c + 16) as *const u32), 0x20);
            assert_eq!(*((c + 0x204) as *const u32), 0x80);
            assert_eq!(*((c + 4) as *const u32), 1);
            assert_eq!((throttle, brake, out), (0.33, 0.12, 0.12));

            // The trace contains road targets but no per-frame pedal outputs.
            // Vary the latter independently. A lift must not update controls
            // or carry over a target or throttle from the previous frame.
            let mut targets = vec![3.98, 4.06, 12., 8., 30., 4.];
            if let Some(file) = std::env::var_os("WINMAC_TEST_DRIVE_LOG") {
                let log = std::fs::read_to_string(file).unwrap();
                let prefix = "DualSense speed limiter mode=Held target_mps=Some(";
                let recorded: Vec<f32> = log.lines()
                    .filter_map(|line| line.split_once(prefix))
                    .map(|(_, v)| v.split_once(')').unwrap().0.parse().unwrap())
                    .collect();
                assert!(!recorded.is_empty(), "no recorded road targets");
                eprintln!("Road target replay {} samples", recorded.len());
                targets.extend(recorded);
            }
            for (i, target) in targets.into_iter().enumerate() {
                let demand = [0.1, 0.65, 0.9, 0.][i % 4];
                *((c + 8) as *mut f32) = target;
                *((c + 12) as *mut f32) = demand;
                let before = (throttle, brake, out);
                assert_eq!(run(42, [0., 0.]).0, Gate::Normal);
                assert_eq!(run(42, [0., 0.88]).0, Gate::Normal);
                assert_eq!(run(42, [0.6, 0.]).0, Gate::Normal);
                assert_eq!(run(43, r2).0, Gate::Normal);
                assert_eq!((throttle, brake, out), before);
                assert_eq!(run(42, r2), (Gate::Held, target));
                assert_eq!(throttle, demand.min(0.7));
                assert_eq!(*((c + 4) as *const u32), i as u32 + 2);
                assert_eq!(*((c + 0x204) as *const u32), 0x80);
            }
            let calls = *(c as *const u32);
            *((c + 0x204) as *mut u32) = 0xa0;
            assert_eq!(run(42, r2).0, Gate::Held);
            assert_eq!(*(c as *const u32), calls);
            assert_eq!(*((c + 0x204) as *const u32), 0xa0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vehicle_limiter_requires_active_throttle_and_yields_to_either_pedal() {
        assert_eq!(decide(0.7, 0., [0., 0.7], 0), Gate::Held);
        assert_eq!(decide(0.879, 0., [0., 0.879], 0), Gate::Held);
        for (a, b, pad) in [
            (0.7, 0.01, [0., 0.7]),
            (0.7, 0., [0.1, 0.7]),
            (0.88, 0., [0., 0.7]),
            (0.7, 0., [0., 0.88]),
            (f32::NAN, 0., [0., 0.7]),
            (0.7, 0., [0., f64::NAN]),
            (0., 1., [1., 0.]),
        ] {
            assert_eq!(decide(a, b, pad, 0), Gate::Normal);
            assert_eq!(decide(a, b, pad, 500), Gate::Normal);
        }
    }
    #[test]
    fn vehicle_limiter_coast_skips_stamp_without_cancelling_an_override() {
        for timer in [0, 1234] {
            for (gas, r2) in [(0.7, 0.), (0.02, 0.05)] {
                assert_eq!(decide(gas, 0., [0., r2], timer), Gate::Normal);
            }
            for (gas, r2) in [(0., 0.), (0., 0.7)] {
                assert_eq!(decide(gas, 0., [0., r2], timer), Gate::Coasting);
            }
            assert_eq!(decide(0., 0., [0., 0.88], timer), Gate::Normal);
            assert_eq!(decide(0.88, 0., [0., 0.], timer), Gate::Normal);
            assert_eq!(decide(0., 0., [0.2, 0.], timer), Gate::Normal);
        }
        assert_eq!(decide(0.7, 0., [0., 0.7], 1234), Gate::Rearming);
        assert_eq!(decide(0.7, 0., [0., 0.7], 0), Gate::Held);
    }

    #[test]
    fn vehicle_limiter_drive_sequence() {
        use Gate::*;
        // The title owns the timer. A coast does not consume it here.
        let steps = [
            (0.70, 0.0, 0, Held),
            (0.00, 0.0, 0, Coasting),
            (0.40, 0.0, 0, Held),
            (0.88, 0.0, 0, Normal),
            (0.00, 0.0, 900, Coasting),
            (0.70, 0.0, 1, Rearming),
            (0.70, 0.0, 0, Held),
            (0.70, 0.2, 0, Normal),
            (0.00, 1.0, 0, Normal),
            (0.00, 0.7, 0, Normal),
            (0.30, 0.0, 500, Rearming),
        ];
        for _ in 0..256 {
            for (r2, l2, timer, expected) in steps {
                assert_eq!(decide(r2 as f32, l2 as f32, [l2, r2], timer), expected);
            }
        }
        for bad in [f64::NAN, f64::INFINITY, -0.01, 1.1] {
            assert_eq!(decide(0.7, 0., [bad, 0.7], 0), Normal);
            assert_eq!(decide(0.7, 0., [0., bad], 0), Normal);
        }
    }

    #[test]
    fn vehicle_limiter_obeys_pedal_bounds() {
        assert_eq!(gas(0.7, 0.8, true), 0.7);
        assert_eq!(gas(0.7, 0.3, true), 0.3);
        assert_eq!(gas(0.7, 0.8, false), 0.8);
    }
}
