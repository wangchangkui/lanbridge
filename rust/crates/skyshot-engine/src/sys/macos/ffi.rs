//! The few CoreFoundation, CoreGraphics and Accessibility calls SkyShot needs.
#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;

pub type Ref = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct CGSize {
    pub w: f64,
    pub h: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

pub type TapCallback = unsafe extern "C" fn(proxy: Ref, kind: u32, event: Ref, user: *mut c_void) -> Ref;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub static kCFBooleanTrue: Ref;
    pub static kCFTypeArrayCallBacks: u8;
    pub static kCFTypeDictionaryKeyCallBacks: u8;
    pub static kCFTypeDictionaryValueCallBacks: u8;
    pub static kCFRunLoopCommonModes: Ref;
    pub fn CFRelease(r: Ref);
    pub fn CFRetain(r: Ref) -> Ref;
    pub fn CFGetTypeID(r: Ref) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFBooleanGetTypeID() -> usize;
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFArrayGetTypeID() -> usize;
    pub fn CFBooleanGetValue(b: Ref) -> u8;
    pub fn CFNumberGetValue(n: Ref, kind: isize, out: *mut c_void) -> u8;
    pub fn CFArrayCreate(alloc: Ref, values: *const Ref, n: isize, callbacks: Ref) -> Ref;
    pub fn CFArrayGetCount(a: Ref) -> isize;
    pub fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
    pub fn CFDictionaryCreate(alloc: Ref, k: *const Ref, v: *const Ref, n: isize, kc: Ref, vc: Ref) -> Ref;
    pub fn CFDictionaryGetValue(d: Ref, key: Ref) -> Ref;
    pub fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, n: isize, encoding: u32, external: u8) -> Ref;
    pub fn CFStringGetLength(s: Ref) -> isize;
    pub fn CFStringGetMaximumSizeForEncoding(n: isize, encoding: u32) -> isize;
    pub fn CFStringGetCString(s: Ref, buf: *mut u8, n: isize, encoding: u32) -> u8;
    pub fn CFMachPortCreateRunLoopSource(alloc: Ref, port: Ref, order: isize) -> Ref;
    pub fn CFRunLoopGetCurrent() -> Ref;
    pub fn CFRunLoopAddSource(rl: Ref, source: Ref, mode: Ref);
    pub fn CFRunLoopRun();
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub static kAXTrustedCheckOptionPrompt: Ref;
    pub fn AXIsProcessTrusted() -> u8;
    pub fn AXIsProcessTrustedWithOptions(options: Ref) -> u8;
    pub fn AXUIElementCreateApplication(pid: i32) -> Ref;
    pub fn AXUIElementCreateSystemWide() -> Ref;
    pub fn AXUIElementSetMessagingTimeout(el: Ref, seconds: f32) -> i32;
    pub fn AXUIElementCopyAttributeValue(el: Ref, name: Ref, out: *mut Ref) -> i32;
    pub fn AXUIElementCopyMultipleAttributeValues(el: Ref, names: Ref, options: u32, out: *mut Ref) -> i32;
    pub fn AXUIElementSetAttributeValue(el: Ref, name: Ref, value: Ref) -> i32;
    pub fn AXUIElementGetPid(el: Ref, pid: *mut i32) -> i32;
    pub fn AXUIElementPerformAction(el: Ref, name: Ref) -> i32;
    pub fn AXUIElementCopyElementAtPosition(el: Ref, x: f32, y: f32, out: *mut Ref) -> i32;
    pub fn AXValueGetTypeID() -> usize;
    pub fn AXValueGetValue(v: Ref, kind: u32, out: *mut c_void) -> u8;
    pub fn AXValueCreate(kind: u32, value: *const c_void) -> Ref;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    pub fn CGRequestScreenCaptureAccess() -> bool;
    pub fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> Ref;
    pub fn CGMainDisplayID() -> u32;
    pub fn CGDisplayBounds(display: u32) -> CGRect;
    pub fn CGGetActiveDisplayList(max: u32, active: *mut u32, count: *mut u32) -> i32;
    pub fn CGGetDisplaysWithPoint(p: CGPoint, max: u32, out: *mut u32, n: *mut u32) -> i32;
    pub fn CGColorSpaceCreateDeviceRGB() -> Ref;
    pub fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, row: usize, space: Ref, info: u32) -> Ref;
    pub fn CGContextSetInterpolationQuality(c: Ref, q: i32);
    pub fn CGContextDrawImage(c: Ref, r: CGRect, image: Ref);
    pub fn CGEventCreate(source: Ref) -> Ref;
    pub fn CGEventCreateMouseEvent(source: Ref, kind: u32, at: CGPoint, button: u32) -> Ref;
    pub fn CGEventCreateKeyboardEvent(source: Ref, code: u16, down: bool) -> Ref;
    pub fn CGEventCreateScrollWheelEvent2(source: Ref, unit: u32, wheels: u32, w1: i32, w2: i32, w3: i32) -> Ref;
    pub fn CGEventKeyboardSetUnicodeString(e: Ref, n: usize, s: *const u16);
    pub fn CGEventSetFlags(e: Ref, flags: u64);
    pub fn CGEventGetFlags(e: Ref) -> u64;
    pub fn CGEventSetIntegerValueField(e: Ref, field: u32, v: i64);
    pub fn CGEventGetIntegerValueField(e: Ref, field: u32) -> i64;
    pub fn CGEventGetLocation(e: Ref) -> CGPoint;
    pub fn CGEventPost(tap: u32, e: Ref);
    pub fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, f: TapCallback, user: *mut c_void) -> Ref;
    pub fn CGEventTapEnable(tap: Ref, on: bool);
}

extern "C" {
    pub fn dlsym(handle: *mut c_void, name: *const u8) -> *mut c_void;
    pub fn proc_pidpath(pid: i32, buf: *mut c_void, n: u32) -> i32;
}

/// dlsym's "look everywhere".
pub const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
const UTF8: u32 = 0x0800_0100;

/// An owned CoreFoundation object.
pub struct Cf(pub Ref);

// CoreFoundation's reference counts are atomic.
unsafe impl Send for Cf {}

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

impl Clone for Cf {
    fn clone(&self) -> Self {
        Cf::keep(self.0)
    }
}

impl Cf {
    /// Holds on to something owned by someone else.
    pub fn keep(r: Ref) -> Self {
        Cf(if r.is_null() { r } else { unsafe { CFRetain(r) } })
    }

    pub fn some(self) -> Option<Self> {
        (!self.0.is_null()).then_some(self)
    }

    pub fn str(s: &str) -> Self {
        Cf(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    pub fn array(items: &[Cf]) -> Self {
        let raw: Vec<Ref> = items.iter().map(|i| i.0).collect();
        Cf(unsafe { CFArrayCreate(std::ptr::null(), raw.as_ptr(), raw.len() as isize, &raw const kCFTypeArrayCallBacks as _) })
    }

    fn is(&self, kind: usize) -> bool {
        !self.0.is_null() && unsafe { CFGetTypeID(self.0) } == kind
    }

    pub fn text(&self) -> Option<String> {
        unsafe {
            if !self.is(CFStringGetTypeID()) {
                return None;
            }
            let n = CFStringGetMaximumSizeForEncoding(CFStringGetLength(self.0), UTF8) + 1;
            let mut buf = vec![0u8; n as usize];
            if CFStringGetCString(self.0, buf.as_mut_ptr(), n, UTF8) == 0 {
                return None;
            }
            buf.truncate(buf.iter().position(|b| *b == 0).unwrap_or(0));
            String::from_utf8(buf).ok()
        }
    }

    pub fn number(&self) -> Option<f64> {
        let mut v = 0f64;
        // 13 is kCFNumberDoubleType.
        unsafe { (self.is(CFNumberGetTypeID()) && CFNumberGetValue(self.0, 13, &mut v as *mut f64 as _) != 0).then_some(v) }
    }

    pub fn truth(&self) -> Option<bool> {
        unsafe { self.is(CFBooleanGetTypeID()).then(|| CFBooleanGetValue(self.0) != 0) }
    }

    pub fn list(&self) -> Vec<Cf> {
        unsafe {
            if !self.is(CFArrayGetTypeID()) {
                return Vec::new();
            }
            (0..CFArrayGetCount(self.0)).map(|i| Cf::keep(CFArrayGetValueAtIndex(self.0, i))).collect()
        }
    }

    /// Value in a dictionary.
    pub fn get(&self, key: &str) -> Cf {
        Cf::keep(unsafe { CFDictionaryGetValue(self.0, Cf::str(key).0) })
    }

    pub fn point(&self) -> Option<CGPoint> {
        let mut v = CGPoint::default();
        unsafe { (self.is(AXValueGetTypeID()) && AXValueGetValue(self.0, 1, &mut v as *mut CGPoint as _) != 0).then_some(v) }
    }

    pub fn size(&self) -> Option<CGSize> {
        let mut v = CGSize::default();
        unsafe { (self.is(AXValueGetTypeID()) && AXValueGetValue(self.0, 2, &mut v as *mut CGSize as _) != 0).then_some(v) }
    }

    /// One attribute of an accessibility element.
    pub fn attr(&self, name: &str) -> Option<Cf> {
        let mut out: Ref = std::ptr::null();
        let r = unsafe { AXUIElementCopyAttributeValue(self.0, Cf::str(name).0, &mut out) };
        if r == 0 { Cf(out).some() } else { None }
    }

    pub fn set(&self, name: &str) -> bool {
        unsafe { AXUIElementSetAttributeValue(self.0, Cf::str(name).0, kCFBooleanTrue) == 0 }
    }
}
