//! Effect authors see a space, not a string of LEDs. One pure sample per site.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Point {
    pub x: f32, // left -1 .. right 1
    pub y: f32, // base 0 .. crown 1
    pub z: f32, // back -1 .. front 1 (0 on planes)
    pub u: f32, // turns around Y, or left to right on a sheet
}
#[derive(Clone, Copy)]
pub struct Clock {
    pub micros: u64,
    pub seed: u32,
}
impl Clock {
    pub fn phase(self, period_ms: u32) -> f32 {
        let period = u64::from(period_ms) * 1000;
        (self.micros % period) as f32 / period as f32
    }
}
#[derive(Clone, Copy, Default, PartialEq, Debug)]
#[repr(transparent)]
pub struct Rgbw(pub [u8; 4]);
impl Rgbw {
    pub fn from_codes(c: [f32; 4]) -> Self {
        Self(c.map(|v| v.round() as u8))
    }
}

// Own buffers for the instance lifetime. No host pointers or JS glue.
#[cfg(target_arch = "wasm32")]
pub mod abi {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Buffers {
        points: Vec<Point>,
        colors: Vec<Rgbw>,
    }
    thread_local! {
        static STATE: RefCell<Buffers> = RefCell::default();
        static SHADER_INPUTS: RefCell<Vec<[Rgbw; 2]>> = const { RefCell::new(Vec::new()) };
    }
    pub fn prepare(count: u32) -> *mut Point {
        STATE.with_borrow_mut(|b| {
            b.points.resize(count as usize, Point::default());
            b.colors.resize(count as usize, Rgbw::default());
            b.points.as_mut_ptr()
        })
    }
    pub fn render(clock: Clock, sample: impl Fn(Point, Clock) -> Rgbw) -> *const Rgbw {
        STATE.with_borrow_mut(|b| {
            for (dst, p) in b.colors.iter_mut().zip(&b.points) {
                *dst = sample(*p, clock);
            }
            b.colors.as_ptr()
        })
    }

    pub fn shader_inputs() -> *mut [Rgbw; 2] {
        let count = STATE.with_borrow(|b| b.points.len());
        SHADER_INPUTS.with_borrow_mut(|inputs| {
            inputs.resize(count, [Rgbw::default(); 2]);
            inputs.as_mut_ptr()
        })
    }

    pub fn blend(progress: f32, sample: impl Fn(Point, f32, Rgbw, Rgbw) -> Rgbw) -> *const Rgbw {
        STATE.with_borrow_mut(|b| {
            SHADER_INPUTS.with_borrow(|inputs| {
                for ((dst, &point), &[from, to]) in b.colors.iter_mut().zip(&b.points).zip(inputs) {
                    *dst = sample(point, progress, from, to);
                }
                b.colors.as_ptr()
            })
        })
    }
}
#[macro_export]
macro_rules! export {
    ($sample:path) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_prepare_v1(count: u32) -> *mut $crate::Point {
            $crate::abi::prepare(count)
        }
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_frame_v1(micros: u64, seed: u32) -> *const $crate::Rgbw {
            $crate::abi::render($crate::Clock { micros, seed }, $sample)
        }
    };
}

/// Bake a scalar arrival field once on map load. No clock or wire addresses.
#[macro_export]
macro_rules! transition {
    ($arrival:path) => {
        #[cfg(target_arch="wasm32")]
        std::thread_local! {
            static SITES:std::cell::RefCell<Vec<$crate::Point>>=const{std::cell::RefCell::new(Vec::new())};
            static FIELD:std::cell::RefCell<Vec<f32>>=const{std::cell::RefCell::new(Vec::new())};
        }
        #[cfg(target_arch="wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_prepare_v1(count:u32)->*mut $crate::Point {
            SITES.with_borrow_mut(|p|{p.resize(count as usize,$crate::Point::default());p.as_mut_ptr()})
        }
        #[cfg(target_arch="wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_transition_v1()->*const f32 {
            SITES.with_borrow(|p|FIELD.with_borrow_mut(|f|{
                f.clear(); f.extend(p.iter().copied().map($arrival));f.as_ptr()
            }))
        }
    };
}

/// Shade an incoming transition as `fn(Point, f32, Rgbw, Rgbw) -> Rgbw`.
/// The arguments are site, linear progress in [0,1], outgoing and incoming RGBW.
#[macro_export]
macro_rules! shader {
    ($sample:path) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_prepare_v1(count: u32) -> *mut $crate::Point {
            $crate::abi::prepare(count)
        }
        // A persistent array with one outgoing/incoming RGBW pair per site.
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_shader_inputs_v1() -> *mut [$crate::Rgbw; 2] {
            $crate::abi::shader_inputs()
        }
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn ml_shader_v1(progress: f32) -> *const $crate::Rgbw {
            $crate::abi::blend(progress, $sample)
        }
    };
}
