//! The supported Series build only. Mirror controller-designated voices after the original
//! fallback has built its sends. No voice edits, replacement of the normal mix or final-output tap.

type Make = unsafe extern "system" fn(usize, *const u8, u32, u8, u8, i32) -> usize;
type Register = unsafe extern "system" fn(usize, usize);
type SendMono = unsafe extern "system" fn(u32, f32, usize, u32);
type Build =
    unsafe extern "system" fn(usize, usize, usize, usize, usize, u32, f32, f32, f32, usize);

const NONE: u32 = u32::MAX;

// SAFETY: manager owns the group table exclusively during audio setup.
unsafe fn create(manager: usize, make: Make, register: Register) -> Option<(u32, usize)> {
    if manager == 0 {
        return None;
    }
    let m = manager as *const u8;
    // SAFETY: the title initializes these fields before the final setup call.
    unsafe {
        let capacity = m.add(0x10).cast::<u32>().read_unaligned();
        let id = m.add(0x14).cast::<u32>().read_unaligned();
        let groups = m.add(0x18).cast::<usize>().read_unaligned();
        let outputs = m.add(0x12d0).cast::<u32>().read_unaligned();
        // Output pointers occupy [0x1240, 0x12d0). Reserve no title IDs.
        if groups == 0 || id == 0 || id >= capacity || id >= 255 || outputs >= 18 {
            return None;
        }
        let expected = groups.checked_add(id as usize * 0x820)?;
        let group = make(manager, c"Pad".as_ptr().cast(), 1, 1, 0, -1);
        if group != expected
            || m.add(0x14).cast::<u32>().read_unaligned() != id + 1
            || m.add(0x18).cast::<usize>().read_unaligned() != groups
            || m.add(0x12d0).cast::<u32>().read_unaligned() != outputs
        {
            return None;
        }
        register(manager, group);
        Some((id, group))
    }
}

struct Voice {
    engine: usize,
    voice: usize,
    a: usize,
    b: usize,
    c: usize,
    route: u32,
    gain: f32,
    other: f32,
    dry: f32,
    sends: usize,
}

// SAFETY: original call arguments from the verified site. The caller owns
// the two 15-entry arrays until this returns. Read only initialized fields.
unsafe fn build(
    v: Voice,
    original: Build,
    append: SendMono,
    active_group: impl FnOnce() -> u32,
) -> Option<bool> {
    // SAFETY: same arguments and ABI. Always build the original sends first.
    unsafe {
        original(
            v.engine, v.voice, v.a, v.b, v.c, v.route, v.gain, v.other, v.dry, v.sends,
        );
        if v.voice == 0 || (v.voice as *const u8).add(0x52e).read() != 6 {
            return None;
        }
        let gain = v.gain * 2.;
        let id = active_group();
        if v.route != 2
            || !(1..255).contains(&id)
            || !gain.is_finite()
            || gain <= 0.
            || v.sends == 0
        {
            return Some(false);
        }
        let word = |offset| {
            (v.sends as *const u8)
                .add(offset)
                .cast::<u32>()
                .read_unaligned()
        };
        let n = word(4);
        if word(0) != 15
            || word(0x50) != 15
            || n != word(0x54)
            || !(1..15).contains(&n)
            || (0..n as usize).any(|i| word(8 + 4 * i) & 0x7fff == id)
        {
            return Some(false);
        }
        // The title can discard inaudible gains. Count only actual appends.
        append(id, gain, v.sends, 0);
        Some(word(4) == n + 1 && word(0x54) == n + 1)
    }
}

#[cfg(windows)]
mod live {
    use super::*;
    use std::sync::{
        OnceLock,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    };
    use winmac_gpu::dualsense;
    use winmac_loader::LoadedImage;

    struct Api {
        manager: usize,
        setup: unsafe extern "system" fn(),
        make: Make,
        register: Register,
        original: Build,
        append: SendMono,
    }
    static API: OnceLock<Api> = OnceLock::new();
    static GROUP: AtomicUsize = AtomicUsize::new(0);
    static ID: AtomicU32 = AtomicU32::new(NONE);
    pub(crate) static VISITS: AtomicU32 = AtomicU32::new(0);
    pub(crate) static COPIES: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn selected(groups: usize, count: u32, group: usize) -> bool {
        let id = ID.load(Ordering::Acquire);
        id != NONE
            && GROUP.load(Ordering::Relaxed) == group
            && super::super::super::selected(groups, count, id as u16, group)
    }

    unsafe extern "system" fn setup() {
        let api = API.get().expect("installed audio setup");
        ID.store(NONE, Ordering::Release);
        // SAFETY: the last group initializer takes no arguments. Run it before
        // adding anything, preserving all existing indices and output slots.
        unsafe {
            (api.setup)();
            let manager = (api.manager as *const usize).read_volatile();
            if let Some((id, group)) = create(manager, api.make, api.register) {
                GROUP.store(group, Ordering::Relaxed);
                ID.store(id, Ordering::Release);
                println!("DualSense speaker Pad group={id}");
            } else {
                eprintln!("DualSense speaker Pad group unavailable, keeping normal audio");
            }
        }
    }

    unsafe extern "system" fn voice(
        engine: usize,
        voice: usize,
        a: usize,
        b: usize,
        c: usize,
        route: u32,
        gain: f32,
        other: f32,
        dry: f32,
        sends: usize,
    ) {
        let api = API.get().expect("installed audio builder");
        let v = Voice {
            engine,
            voice,
            a,
            b,
            c,
            route,
            gain,
            other,
            dry,
            sends,
        };
        // SAFETY: this is the exact call site that owns the temporary arrays.
        let copied = unsafe {
            build(v, api.original, api.append, || {
                if dualsense::speaker_enabled() {
                    ID.load(Ordering::Acquire)
                } else {
                    NONE
                }
            })
        };
        if let Some(copied) = copied {
            if super::super::live::tracing() {
                VISITS.fetch_add(1, Ordering::Relaxed);
                if copied {
                    COPIES.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    // SAFETY: verified original image hash. Preflight all callees and both
    // instructions before installing anything, before title threads exist.
    pub(crate) unsafe fn install(image: &LoadedImage) -> anyhow::Result<()> {
        let check = |rva: u32, bytes: &[u8]| -> anyhow::Result<usize> {
            let p = image.code_address(rva)?;
            image.code_address(rva + bytes.len() as u32 - 1)?;
            // SAFETY: small contiguous range inside the verified code section.
            anyhow::ensure!(
                unsafe { std::slice::from_raw_parts(p as *const u8, bytes.len()) } == bytes,
                "unexpected speaker code at {rva:#x}"
            );
            Ok(p)
        };
        const SETUP: [u8; 5] = [0xe8, 0x89, 0x52, 0xf8, 0x03];
        const BUILD: [u8; 5] = [0xe8, 0x1e, 0x02, 0, 0];
        let init = check(0x1d2_dda2, &SETUP)?;
        let builder = check(0x4de_67fd, &BUILD)?;
        // SAFETY: verified x64 Windows signatures. The first hook is inert
        // without an ID if a relay for the second call cannot be allocated.
        unsafe {
            use std::mem::transmute;
            let api = Api {
                manager: image.base() + super::super::super::MANAGER,
                setup: transmute::<usize, unsafe extern "system" fn()>(check(
                    0x5cb_3030,
                    &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38],
                )?),
                make: transmute::<usize, Make>(check(
                    0x180_e380,
                    &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
                )?),
                register: transmute::<usize, Register>(check(
                    0x58f_baa0,
                    &[0x48, 0x63, 0x81, 0xd0, 0x12, 0, 0],
                )?),
                original: transmute::<usize, Build>(check(
                    0x4de_6a20,
                    &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                )?),
                append: transmute::<usize, SendMono>(check(
                    0x4de_7800,
                    &[0x48, 0x83, 0xec, 0x48, 0x83, 0xf9, 0xff, 0x74, 0x43],
                )?),
            };
            anyhow::ensure!(API.set(api).is_ok(), "speaker mix already initialized");
            winmac_loader::call_site(builder, &BUILD, voice as *const () as usize)?;
            winmac_loader::call_site(init, &SETUP, setup as *const () as usize)?;
        }
        Ok(())
    }
}

#[cfg(windows)]
pub(super) use live::{COPIES, VISITS, install, selected};

#[cfg(test)]
mod tests {
    use super::*;

    // Exercise the real wrapper contract with synthetic title state only.
    unsafe extern "system" fn original(
        engine: usize,
        voice: usize,
        a: usize,
        b: usize,
        c: usize,
        route: u32,
        gain: f32,
        other: f32,
        dry: f32,
        sends: usize,
    ) {
        // SAFETY: the fixture owns these live counters and both arrays.
        unsafe {
            let out = &mut *(engine as *mut [usize; 10]);
            *out = [
                out[0] + 1,
                voice,
                a,
                b,
                c,
                route as usize,
                gain.to_bits() as usize,
                other.to_bits() as usize,
                dry.to_bits() as usize,
                sends,
            ];
            if sends != 0 {
                (sends as *mut u32).add(2).write(3);
            }
        }
    }

    unsafe extern "system" fn append(id: u32, gain: f32, sends: usize, chan: u32) {
        // SAFETY: both counts checked by the wrapper. Simulate the title's append.
        unsafe {
            let p = sends as *mut u32;
            let n = p.add(1).read() as usize;
            p.add(2 + n).write(id);
            p.add(24 + 16 * n + chan as usize).write(gain.to_bits());
            p.add(1).write(n as u32 + 1);
            p.add(21).write(n as u32 + 1);
        }
    }

    #[test]
    fn speaker_keeps_original_sends_and_only_mirrors_controller_fallback() {
        for (selector, route, id, gain, n, matrices, capacity, copy) in [
            (6, 2, 8, 0.25, 1, 1, 15, true),
            (6, 2, 8, 0.5, 14, 14, 15, true),
            (0, 2, 8, 0.25, 1, 1, 15, false),
            (2, 2, 8, 0.25, 1, 1, 15, false),
            (7, 2, 8, 0.25, 1, 1, 15, false),
            (6, 6, 8, 0.25, 1, 1, 15, false),
            (6, 2, NONE, 0.25, 1, 1, 15, false),
            (6, 2, 0, 0.25, 1, 1, 15, false),
            (6, 2, 3, 0.25, 1, 1, 15, false),
            (6, 2, 8, 0.25, 15, 15, 15, false),
            (6, 2, 8, 0.25, 1, 2, 15, false),
            (6, 2, 8, 0.25, 1, 1, 16, false),
            (6, 2, 8, 0.25, 0, 0, 15, false),
            (6, 2, 8, 0., 1, 1, 15, false),
            (6, 2, 8, f32::INFINITY, 1, 1, 15, false),
            (6, 2, 8, f32::NAN, 1, 1, 15, false),
        ] {
            let mut data = [0u8; 0x52f];
            data[0x52e] = selector;
            let voice = data.as_ptr() as usize;
            let mut seen = [0usize; 10];
            let mut buf = [0u32; 0x420 / 4];
            buf[0] = capacity;
            buf[1] = n;
            buf[20] = 15;
            buf[21] = matrices;
            buf[24] = 0.375f32.to_bits();
            let sends = buf.as_mut_ptr() as usize;
            let mut expected = buf;
            expected[2] = 3;
            if copy {
                expected[1] += 1;
                expected[21] += 1;
                expected[2 + n as usize] = id;
                expected[24 + 16 * n as usize] = (gain * 2.).to_bits();
            }
            let v = Voice {
                engine: seen.as_mut_ptr() as usize,
                voice,
                a: 10,
                b: 11,
                c: 12,
                route,
                gain,
                other: 0.4,
                dry: 0.5,
                sends,
            };
            // SAFETY: synchronous fixture, all pointers refer to stack buffers above.
            let result = unsafe { build(v, original, append, || id) };
            assert_eq!(result, (selector == 6).then_some(copy));
            assert_eq!(
                seen,
                [
                    1,
                    voice,
                    10,
                    11,
                    12,
                    route as usize,
                    gain.to_bits() as usize,
                    0.4f32.to_bits() as usize,
                    0.5f32.to_bits() as usize,
                    sends
                ]
            );
            assert_eq!(data[0x52e], selector);
            assert_eq!(buf, expected);
        }
    }

    unsafe extern "system" fn make(
        manager: usize,
        name: *const u8,
        channels: u32,
        output: u8,
        flag: u8,
        index: i32,
    ) -> usize {
        // SAFETY: synthetic manager with room for the same fields as the title.
        unsafe {
            let m = manager as *mut u32;
            if std::ffi::CStr::from_ptr(name.cast()) != c"Pad"
                || (channels, output, flag, index) != (1, 1, 0, -1)
            {
                return 0;
            }
            let n = m.add(5).read();
            m.add(5).write(n + 1);
            m.add(6).cast::<usize>().read_unaligned() + n as usize * 0x820
        }
    }

    unsafe extern "system" fn register(manager: usize, group: usize) {
        // SAFETY: test output marker in the synthetic manager.
        unsafe {
            (manager as *mut usize).write_unaligned(group);
        }
    }

    #[test]
    fn speaker_registers_only_with_space_for_a_new_group_and_output() {
        for (id, capacity, outputs, ok) in [
            (4, 5, 17, true),
            (4, 4, 2, false),
            (4, 5, 18, false),
            (255, 256, 1, false),
            (0, 1, 0, false),
        ] {
            let mut m = [0u32; 0x12d4 / 4];
            m[4] = capacity;
            m[5] = id;
            m[6] = 4096;
            m[0x12d0 / 4] = outputs;
            // SAFETY: dummy group addresses are compared only, never dereferenced.
            let group = unsafe { create(m.as_mut_ptr() as usize, make, register) };
            assert_eq!(group, ok.then_some((id, 4096 + id as usize * 0x820)));
            assert_eq!(m[5], id + u32::from(ok));
            assert_eq!(m[0] != 0, ok);
        }
    }
}
