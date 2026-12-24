//! Capacitive map gestures, delivered only from the live map camera
//! lookup. Series layout and camera helpers adapted from
//! earlier GPL-3.0-or-later projects (see NOTICE).
//! No cursor injection, simulated sticks or global zoom buttons.

#[repr(C, align(16))]
struct Point([f32; 4]);

type GetCamera = unsafe extern "system" fn(usize) -> usize;
type ToWorld = unsafe extern "system" fn(usize, *const Point, f32, *mut Point) -> u8;
type Pan = unsafe extern "system" fn(usize, *const Point) -> u8;
type Zoom = unsafe extern "system" fn(usize, f32, *const Point) -> u8;
type Notify = unsafe extern "system" fn(usize);

struct Map {
    camera: GetCamera,
    world: ToWorld,
    pan: Pan,
    zoom: Zoom,
    notify: Notify,
}

fn movement([dx, dy, zoom]: [f32; 3]) -> Option<(Point, f32)> {
    if [dx, dy, zoom]
        .iter()
        .any(|x| !x.is_finite() || x.abs() > 0.25)
        || (dx == 0. && dy == 0. && zoom == 0.)
    {
        return None;
    }
    let pivot = Point([0.5 + dx, 0.5 + dy, 0., 0.]);
    Some((pivot, 1.24_f32.powf(zoom * (1100. / 120.))))
}

impl Map {
    // SAFETY: cam is the current MapCam returned to its own update call.
    // The viewport is borrowed only during this call on the title thread.
    unsafe fn viewport(&self, cam: usize) -> Option<usize> {
        if cam < 65536 || cam & 15 != 0 {
            return None;
        }
        // SAFETY: visible map widget, viewport, opening and interior flags
        // have these offsets on the one build accepted by install().
        unsafe {
            if (*(cam as *const usize)) == 0
                || (*((cam + 0x148) as *const u32)) & 0x400 != 0
                || *((cam + 0x153) as *const u8) != 1
                || *((cam + 0x155) as *const u8) != 1
                || *((cam + 0x450) as *const u32) != 0
                || *((cam + 0x3cc) as *const u8) != 0
            {
                return None;
            }
            let vp = *((cam + 0x1c0) as *const usize);
            (vp >= 65536 && vp & 3 == 0).then_some(vp)
        }
    }

    // SAFETY: cam and vp have been checked by viewport on this update.
    unsafe fn apply(&self, cam: usize, vp: usize, motion: [f32; 3]) {
        let Some((end, factor)) = movement(motion) else {
            return;
        };
        let center = Point([0.5, 0.5, 0., 0.]);
        // SAFETY: verified map procedures on the update thread. All vector
        // arguments are aligned stack locals and the return values are checked.
        unsafe {
            let mut changed = false;
            if motion[0] != 0. || motion[1] != 0. {
                let z = *((cam + 0x308) as *const f32);
                let mut a = Point([f32::NAN; 4]);
                let mut b = Point([f32::NAN; 4]);
                if z.is_finite()
                    && (self.world)(vp, &center, z, &mut a) != 0
                    && (self.world)(vp, &end, z, &mut b) != 0
                {
                    let dx = a.0[0] - b.0[0];
                    let dy = a.0[1] - b.0[1];
                    if (0.0..=8000.).contains(&dx.hypot(dy)) && (dx != 0. || dy != 0.) {
                        (self.pan)(cam, &Point([dx, dy, 0., 0.]));
                        changed = true;
                    }
                }
            }
            if factor != 1. {
                (self.zoom)(cam, factor, &center);
                changed = true;
            }
            if changed {
                (self.notify)(cam);
            }
        }
    }
}

#[cfg(windows)]
static MAP: std::sync::OnceLock<Map> = std::sync::OnceLock::new();

#[cfg(windows)]
unsafe extern "system" fn camera(holder: usize) -> usize {
    let Some(map) = MAP.get() else { return 0 };
    // SAFETY: the original camera lookup runs exactly once with the live
    // widget holder. The camera is never cached across calls.
    unsafe {
        let cam = (map.camera)(holder);
        if let Some(vp) = map.viewport(cam) {
            map.apply(cam, vp, winmac_gpu::dualsense::map_motion());
        }
        cam
    }
}

/// # Safety
/// The title image, bound and not running.
#[cfg(windows)]
pub(super) unsafe fn install(image: &winmac_loader::LoadedImage) -> anyhow::Result<()> {
    const LOOKUP: u32 = 0x232_4020;
    const SITE: u32 = 0x232_2ec3;
    let checked = |rva, expected: &[u8]| -> anyhow::Result<usize> {
        let at = image.code_address(rva)?;
        image.code_address(rva + expected.len() as u32 - 1)?;
        // SAFETY: verified code range of the mapped title before threads start.
        let found = unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) };
        anyhow::ensure!(found == expected, "map routine mismatch");
        Ok(at)
    };
    // SAFETY: matching entries, Win64 signatures, and
    // a camera call site in the map input update only.
    unsafe {
        let map = Map {
            camera: std::mem::transmute::<usize, GetCamera>(checked(
                LOOKUP,
                &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
            )?),
            world: std::mem::transmute::<usize, ToWorld>(checked(
                0x22d_a8c0,
                &[0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce],
            )?),
            pan: std::mem::transmute::<usize, Pan>(checked(
                0x22d_aac0,
                &[0x56, 0x48, 0x83, 0xec, 0x60],
            )?),
            zoom: std::mem::transmute::<usize, Zoom>(checked(
                0x22d_af20,
                &[0x48, 0x83, 0xec, 0x28, 0x48, 0x83, 0xb9, 0xc0, 1, 0, 0, 0],
            )?),
            notify: std::mem::transmute::<usize, Notify>(checked(
                0x22c_9be0,
                &[0x56, 0x48, 0x83, 0xec, 0x40, 0xc4, 0xe2, 0x79],
            )?),
        };
        let site = image.code_address(SITE)?;
        image.code_address(SITE + 4)?;
        anyhow::ensure!(MAP.set(map).is_ok(), "map lookup already installed");
        let [a, b, c, d] = (LOOKUP - SITE - 5).to_le_bytes();
        winmac_loader::call_site(site, &[0xe8, a, b, c, d], camera as *const () as usize)?;
    }
    winmac_gpu::dualsense::Observer::Map.installed();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    static CALLED: AtomicU32 = AtomicU32::new(0);
    unsafe extern "system" fn lookup(n: usize) -> usize {
        n
    }
    unsafe extern "system" fn world(_: usize, p: *const Point, _: f32, out: *mut Point) -> u8 {
        // SAFETY: the caller passes two live Points.
        unsafe {
            (*out).0 = (*p).0;
        }
        1
    }
    unsafe extern "system" fn pan(_: usize, p: *const Point) -> u8 {
        // SAFETY: the caller passes a live aligned Point.
        if unsafe { (*p).0 } == [-0.125, 0.25, 0., 0.] {
            CALLED.fetch_or(1, Ordering::Relaxed);
        }
        1
    }
    unsafe extern "system" fn zoom(_: usize, factor: f32, _: *const Point) -> u8 {
        if factor > 1. {
            CALLED.fetch_or(2, Ordering::Relaxed);
        }
        1
    }
    unsafe extern "system" fn notify(_: usize) {
        CALLED.fetch_or(4, Ordering::Relaxed);
    }

    #[test]
    fn pad_map_checks_visibility_and_pans_and_zooms_on_the_camera() {
        let map = Map {
            camera: lookup,
            world,
            pan,
            zoom,
            notify,
        };
        assert!(movement([0.; 3]).is_none());
        assert!(movement([0., f32::NAN, 0.]).is_none());
        assert!(movement([0., 0., 1.]).is_none());
        assert!(movement([0., 0., -0.05]).unwrap().1 < 1.);
        #[repr(align(16))]
        struct Widget([u8; 0x500]);
        let mut w = Widget([0; 0x500]);
        w.0[..8].copy_from_slice(&1usize.to_ne_bytes());
        w.0[0x1c0..0x1c8].copy_from_slice(&0x10000usize.to_ne_bytes());
        let cam = w.0.as_mut_ptr() as usize;
        // SAFETY: fixture lives through every callback. The viewport value
        // is opaque to the fake projection function.
        unsafe {
            assert_eq!((map.camera)(cam), cam);
            assert!(map.viewport(cam).is_none());
            w.0[0x153] = 1;
            w.0[0x155] = 1;
            let vp = map.viewport(cam).unwrap();
            map.apply(cam, vp, [0.125, -0.25, 0.1]);
            assert_eq!(CALLED.load(Ordering::Relaxed), 7);
            for i in [0x148 + 1, 0x450, 0x3cc] {
                w.0[i] = 4;
                assert!(map.viewport(cam).is_none());
                w.0[i] = 0;
            }
        }
    }
}
