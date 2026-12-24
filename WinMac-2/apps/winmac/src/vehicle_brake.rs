//! The title sends L2 effects on changes, independently of the per-frame
//! vehicle producer. The slot, effect layout and VEH_BRAKE_HEAVY signature
//! follow earlier GPL-3.0-or-later projects (see NOTICE).
//! The additional brake shape follows a labelled capture from the same sources. Only named L2 effects can
//! sustain a brake stop, and only for the vehicle token observed with them.

use winmac_gpu::dualsense::BrakeHint;

const HEAVY: [u8; 10] = [0, 0, 0, 2, 3, 5, 5, 3, 2, 2];
const BRAKE: [u8; 10] = [0, 0, 0, 0, 0, 0, 2, 3, 2, 2];
// Seen both before and after braking. This is not evidence of direction.
const LIGHT: [u8; 10] = [0, 0, 0, 0, 0, 0, 0, 2, 1, 1];
// Paired in a forward brake capture. The second also appeared during
// coasting with both triggers released. Neither can request force on its own.
const ALT_LIGHT: [u8; 10] = [0, 0, 0, 0, 0, 0, 2, 2, 1, 1];
const ALT_CONFIRM: [u8; 10] = [0, 0, 0, 0, 0, 2, 3, 3, 2, 2];

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Effect {
    kind: u8,
    values: [u8; 16],
}

const OFF: Effect = Effect {
    kind: 2,
    values: [0; 16],
};

impl Effect {
    // Read only the fields present in the specific subtype. No title
    // pointer is stored, and an unknown effect releases only its target.
    fn size(target: u32, kind: i32) -> Option<usize> {
        Some(match (target, kind) {
            (_, 2) => 0,
            (4, 1) => 3,
            (2 | 3, 3) => 2,
            (2 | 3, 4 | 5) => 3,
            (2 | 3, 7) => 10,
            (2 | 3, 8) => 4,
            (2 | 3, 9) => 11,
            _ => return None,
        })
    }

    fn brake(self, expanded: bool) -> bool {
        self.kind == 7 && (self.values[..10] == HEAVY || (expanded && self.values[..10] == BRAKE))
    }

    fn prepare(self, early: bool) -> bool {
        early && self.kind == 7 && self.values[..10] == LIGHT
    }

    fn hint(self, early: bool) -> BrakeHint {
        if self.prepare(early) {
            BrakeHint::Prepare
        } else if early && self.kind == 7 && self.values[..10] == ALT_LIGHT {
            BrakeHint::AlternatePrepare
        } else if early && self.kind == 7 && self.values[..10] == ALT_CONFIRM {
            BrakeHint::AlternateConfirm
        } else {
            BrakeHint::None
        }
    }
}

type Changes = [Option<Effect>; 3];

// None leaves that target alone. A malformed list clears all three.
// SAFETY: the title owns the list, its array and the live objects for the
// duration of this call. The supplied lookup checks their kind.
unsafe fn effects(
    list: *const u8,
    expanded: bool,
    kind: impl Fn(*const u8) -> Option<i32>,
) -> Changes {
    let clear = [Some(OFF); 3];
    if list.is_null() {
        return clear;
    }
    // SAFETY: the supported build's list starts with a pointer and a u32 count.
    let (objects, count) = unsafe {
        (
            list.cast::<*const *const u8>().read_unaligned(),
            list.add(8).cast::<u32>().read_unaligned(),
        )
    };
    if count == 0 {
        return [None; 3];
    }
    if objects.is_null() || count > 64 {
        return clear;
    }
    let mut changes = [None; 3];
    for index in 0..count as usize {
        // SAFETY: the bounded list contains count pointers.
        let object = unsafe { objects.add(index).read_unaligned() };
        if object.is_null() {
            return clear;
        }
        // SAFETY: every effect has a u32 target following its vtable.
        let target = unsafe { object.add(8).cast::<u32>().read_unaligned() };
        if !(2..=4).contains(&target) || (!expanded && target != 2) {
            continue;
        }
        let slot = &mut changes[(target - 2) as usize];
        *slot = Some(OFF);
        let Some(ty) = kind(object) else { continue };
        let Some(n) = Effect::size(target, ty) else {
            continue;
        };
        if n == 0 || (!expanded && ty != 7) {
            continue;
        }
        let mut values = [0; 16];
        // SAFETY: length is bounded by the fields of the verified effect type.
        unsafe { std::ptr::copy_nonoverlapping(object.add(16), values.as_mut_ptr(), n) };
        *slot = Some(Effect {
            kind: ty as u8,
            values,
        });
    }
    changes
}

#[cfg(windows)]
pub(super) use title::{install, installed};

#[cfg(windows)]
mod title {
    use super::{Changes, OFF, effects};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use winmac_gpu::dualsense;
    use winmac_loader::LoadedImage;

    type Apply = unsafe extern "system" fn(*mut u8, *const u8) -> u8;
    type Kind = unsafe extern "system" fn(*const u8) -> i32;
    const SLOT: u32 = 0x65f_1cf0;
    const APPLY: u32 = 0xc1_6250;

    struct Hook {
        image: LoadedImage,
        original: Apply,
        trace: Option<Mutex<Changes>>,
        expanded: bool,
        brakes: bool,
        early: bool,
    }
    static HOOK: OnceLock<Hook> = OnceLock::new();

    pub(crate) fn installed() -> bool {
        HOOK.get().is_some()
    }

    impl Hook {
        // SAFETY: object is a live effect supplied to this build's pad handler.
        unsafe fn kind(&self, object: *const u8) -> Option<i32> {
            // SAFETY: each effect begins with its vtable address.
            let table = unsafe { object.cast::<usize>().read_unaligned() };
            let base = self.image.base();
            let offset = u32::try_from(table.checked_sub(base)?).ok()?;
            let end = offset.checked_add(16)?;
            // Require the first two methods to lie in read-only image data.
            if !table.is_multiple_of(8)
                || !self.image.info().sections.iter().any(|s| {
                    s.characteristics & 0xe000_0000 == 0x4000_0000
                        && s.rva <= offset
                        && s.rva
                            .checked_add(s.virtual_size)
                            .is_some_and(|limit| end <= limit)
                })
            {
                return None;
            }
            // SAFETY: the second slot is in the checked read-only range.
            let address = unsafe { (table as *const usize).add(1).read() };
            let rva = u32::try_from(address.checked_sub(base)?).ok()?;
            let checked = self.image.code_address(rva).ok()?;
            // SAFETY: second method of an effect in this exact build is its
            // kind getter. Both vtable and function belong to the title.
            let getter = unsafe { std::mem::transmute::<usize, Kind>(checked) };
            // SAFETY: the title still owns the effect during this callback.
            Some(unsafe { getter(object) })
        }
    }

    unsafe extern "system" fn apply(pad: *mut u8, list: *const u8) -> u8 {
        let Some(hook) = HOOK.get() else { return 0 };
        // SAFETY: original method, arguments and return value are unchanged.
        let result = unsafe { (hook.original)(pad, list) };
        let Some(sample) = dualsense::vehicle_pad() else {
            return result;
        };
        // SAFETY: the caller owns the list until this callback returns. Never
        // retain title pointers or call title code with a controller lock held.
        let changes = unsafe { effects(list, hook.expanded, |object| hook.kind(object)) };
        for (i, change) in changes.into_iter().enumerate() {
            let Some(effect) = change else { continue };
            if i == 0 && hook.brakes {
                let strength = if effect.brake(hook.expanded) {
                    super::super::NOTCH_STRENGTH
                } else {
                    0
                };
                dualsense::vehicle_brake(&sample, strength, effect.hint(hook.early));
            }
            if hook.expanded {
                // A delayed brake must never become a generic resistance
                // request after exiting the vehicle, even when braking is off.
                let output = if i == 0 && effect.brake(true) {
                    OFF
                } else {
                    effect
                };
                dualsense::title_effect(&sample, i as u8 + 2, output.kind, output.values);
            }
            if let Some(trace) = &hook.trace {
                let mut last = trace.lock().unwrap_or_else(PoisonError::into_inner);
                if last[i].replace(effect) != Some(effect) {
                    tracing::info!(target_id = i + 2, kind = effect.kind, curve = ?&effect.values[..11],
                        brake = i == 0 && effect.brake(hook.expanded), packet = sample.packet,
                        l2 = sample.triggers[0], r2 = sample.triggers[1],
                        hint = ?effect.hint(i == 0 && hook.early), "DualSense title effect");
                }
            }
        }
        result
    }

    /// # Safety
    /// Called only after the vehicle observer has verified its call site,
    /// before any title thread starts.
    pub(crate) unsafe fn install(
        image: &LoadedImage,
        trace: bool,
        expanded: bool,
        brakes: bool,
    ) -> anyhow::Result<()> {
        let expected = image.code_address(APPLY)?;
        // SAFETY: the loader verifies a data pointer slot in the bound image.
        let current = unsafe { image.read_pointer(SLOT)? };
        anyhow::ensure!(current == expected, "unexpected controller handler");
        // SAFETY: the checked slot points at this build's exact pad handler.
        let original = unsafe { std::mem::transmute::<usize, Apply>(expected) };
        // SAFETY: no title thread can dispatch this slot until startup finishes.
        anyhow::ensure!(HOOK.get().is_none(), "already installed");
        let hook = Hook {
            image: image.clone(),
            original,
            trace: trace.then(Mutex::default),
            expanded,
            brakes,
            early: brakes
                && expanded
                && std::env::var("WINMAC_DUALSENSE_EARLY_BRAKE").as_deref() == Ok("1"),
        };
        let early = hook.early;
        // SAFETY: validated data slot, no running title and identical callback ABI.
        unsafe { image.write_pointer(SLOT, apply as Apply as usize)? };
        anyhow::ensure!(HOOK.set(hook).is_ok(), "already installed");
        if early {
            println!("DualSense      early L2 preparation enabled");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct Record {
        kind: u64,
        target: u32,
        reserved: u32,
        data: [u8; 16],
    }

    fn record(kind: u64, target: u32, data: &[u8]) -> Record {
        let mut r = Record {
            kind,
            target,
            reserved: 0,
            data: [0; 16],
        };
        r.data[..data.len()].copy_from_slice(data);
        r
    }

    fn scan(records: &[&Record], expanded: bool) -> Changes {
        let objects: Vec<_> = records
            .iter()
            .map(|r| std::ptr::from_ref(*r).cast::<u8>())
            .collect();
        let list = [objects.as_ptr() as usize, objects.len()];
        // SAFETY: the fixtures are live records with the test kind first.
        unsafe {
            effects(list.as_ptr().cast(), expanded, |p| {
                i32::try_from(p.cast::<u64>().read_unaligned()).ok()
            })
        }
    }

    // Optional local trace. Re-run the actual decoder on the recorded L2
    // payloads. No trace or title data is needed in the repository.
    #[test]
    fn vehicle_brake_replay() {
        let trace = match std::env::var_os("WINMAC_TEST_DRIVE_LOG") {
            Some(file) => std::fs::read_to_string(file).unwrap(),
            None => [LIGHT, BRAKE, HEAVY, [0; 10]].into_iter()
                .zip([false, true, true, false])
                .map(|(curve, brake)| {
                    format!("DualSense title effect target_id=2 kind=7 curve={curve:?} brake={brake}\n")
                })
                .collect(),
        };
        let (mut count, mut confirmed, mut candidates) = (0, 0, 0);
        for line in trace.lines() {
            let Some((_, row)) = line.split_once("DualSense title effect target_id=2 kind=") else {
                continue;
            };
            let (kind, tail) = row.split_once(" curve=[").unwrap();
            let (values, result) = tail.split_once("] brake=").unwrap();
            let curve: Vec<u8> = values.split(", ").map(|v| v.parse().unwrap()).collect();
            let effect = scan(&[&record(kind.parse().unwrap(), 2, &curve)], true)[0].unwrap();
            assert_eq!(effect.brake(true), result.split_whitespace().next().unwrap().parse::<bool>().unwrap());
            assert!(!effect.prepare(false));
            assert!(!effect.prepare(true) || !effect.brake(true));
            count += 1;
            confirmed += usize::from(effect.brake(true));
            candidates += usize::from(effect.prepare(true));
        }
        assert!(count > 0, "no L2 trace events");
        eprintln!("L2 replay {count} records, {confirmed} confirmed, {candidates} light");
    }

    #[test]
    fn vehicle_brake_alternate_hints_never_request_direct_force() {
        for (curve, hint) in [
            (ALT_LIGHT, BrakeHint::AlternatePrepare),
            (ALT_CONFIRM, BrakeHint::AlternateConfirm),
        ] {
            let effect = scan(&[&record(7, 2, &curve)], true)[0].unwrap();
            assert_eq!(effect.hint(true), hint);
            assert_eq!(effect.hint(false), BrakeHint::None);
            assert!(!effect.brake(true) && !effect.brake(false));
            assert_eq!(Effect { kind: 9, ..effect }.hint(true), BrakeHint::None);
            assert_eq!(scan(&[&record(7, 3, &curve)], true)[0], None);
            for zone in 0..10 {
                let mut changed = effect;
                changed.values[zone] ^= 1;
                assert_eq!(changed.hint(true), BrakeHint::None);
            }
        }
    }

    #[test]
    fn vehicle_light_l2_is_only_an_opt_in_candidate() {
        let light = scan(&[&record(7, 2, &LIGHT)], true)[0].unwrap();
        assert!(!light.brake(true) && !light.prepare(false));
        assert!(light.prepare(true));
        assert!(!Effect { kind: 9, ..light }.prepare(true));
        assert_eq!(scan(&[&record(7, 3, &LIGHT)], true)[0], None);
        for zone in 0..10 {
            let mut changed = light;
            changed.values[zone] ^= 1;
            assert!(!changed.prepare(true));
        }
        for preset in [HEAVY, BRAKE] {
            assert!(
                !scan(&[&record(7, 2, &preset)], true)[0]
                    .unwrap()
                    .prepare(true)
            );
        }
        assert!(!OFF.prepare(true));
    }

    #[test]
    fn vehicle_brake_requires_an_exact_known_l2_preset() {
        for preset in [HEAVY, BRAKE] {
            let l = record(7, 2, &preset);
            assert_eq!(scan(&[&l], false)[0].unwrap().brake(false), preset == HEAVY);
            assert!(scan(&[&l], true)[0].unwrap().brake(true));
            for zone in 0..10 {
                let mut other = preset;
                other[zone] ^= 1;
                assert!(!scan(&[&record(7, 2, &other)], true)[0].unwrap().brake(true));
            }
        }
        assert_eq!(scan(&[&record(7, 3, &BRAKE)], true)[0], None);
    }

    #[test]
    fn vehicle_effects_are_independent_bounded_and_last_change_wins() {
        let l = record(7, 2, &HEAVY);
        let r = record(9, 3, &[4; 11]);
        let light = record(1, 4, &[30, 40, 50, 99]);
        let off = record(2, 2, &[]);
        let changes = scan(&[&l, &r, &light, &off], true);
        assert_eq!(changes[0], Some(OFF));
        assert_eq!(
            changes[1].unwrap().values[..12],
            [4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 0]
        );
        assert_eq!(changes[2].unwrap().values[..4], [30, 40, 50, 0]);
        assert_eq!(scan(&[&r, &light], false), [None; 3]);
        assert_eq!(scan(&[&off, &l], true)[0].unwrap().kind, 7);
        assert_eq!(scan(&[&l, &record(u64::MAX, 2, &[])], true)[0], Some(OFF));
        assert_eq!(scan(&[], true), [None; 3]);
        assert_eq!(scan(&[&r; 65], true), [Some(OFF); 3]);
        let null = std::ptr::null::<u8>();
        let list = [std::ptr::addr_of!(null) as usize, 1];
        // SAFETY: the null element must clear output without dereferencing it.
        let invalid = unsafe { effects(list.as_ptr().cast(), true, |_| None) };
        assert_eq!(invalid, [Some(OFF); 3]);
        for (kind, n) in [(3, 2), (4, 3), (5, 3), (7, 10), (8, 4), (9, 11)] {
            let effect = scan(&[&record(kind, 3, &[1; 16])], true)[1].unwrap();
            assert_eq!(effect.values[..n], vec![1; n]);
            assert_eq!(effect.values[n..], vec![0; 16 - n]);
        }
    }
}
