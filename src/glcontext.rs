//! An OpenGL context with no window of its own: EGL on Android and Linux, WGL
//! on Windows. The libraries are opened when they are first needed, so ezps
//! still starts where there are none.

use std::ffi::{CStr, c_void};
#[cfg(not(target_os = "macos"))]
use std::ffi::{c_char, c_int};

#[cfg(not(target_os = "macos"))]
type Ptr = *mut c_void;

#[cfg(not(any(windows, target_os = "macos")))]
mod own {
    use super::*;

    unsafe extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> Ptr;
        fn dlsym(library: Ptr, name: *const c_char) -> Ptr;
    }

    type GetProc = unsafe extern "C" fn(*const c_char) -> Ptr;
    type MakeCurrent = unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32;
    type Destroy = unsafe extern "C" fn(Ptr, Ptr) -> u32;

    pub struct Context {
        display: Ptr,
        surface: Ptr,
        context: Ptr,
        library: Ptr,
        get_proc: GetProc,
    }

    /// The function `name` of the EGL library, as the type the caller gives it.
    macro_rules! egl {
        ($lib:expr, $name:literal, $t:ty) => {{
            let f = unsafe { dlsym($lib, $name.as_ptr()) };
            if f.is_null() {
                return Err(format!("EGL has no {:?}", $name));
            }
            // SAFETY: the types are those of the EGL 1.4 headers.
            unsafe { std::mem::transmute::<Ptr, $t>(f) }
        }};
    }

    impl Context {
        pub fn new() -> Result<Self, String> {
            let library = [c"libEGL.so.1", c"libEGL.so"]
                .into_iter()
                .map(|name| unsafe { dlopen(name.as_ptr(), 2) })
                .find(|l| !l.is_null())
                .ok_or("there is no EGL library")?;
            let get_proc = egl!(library, c"eglGetProcAddress", GetProc);
            let get_display = egl!(library, c"eglGetDisplay", unsafe extern "C" fn(Ptr) -> Ptr);
            let initialize = egl!(library, c"eglInitialize", unsafe extern "C" fn(Ptr, *mut c_int, *mut c_int) -> u32);
            let bind = egl!(library, c"eglBindAPI", unsafe extern "C" fn(u32) -> u32);
            type Choose = unsafe extern "C" fn(Ptr, *const c_int, *mut Ptr, c_int, *mut c_int) -> u32;
            let choose = egl!(library, c"eglChooseConfig", Choose);
            type Create = unsafe extern "C" fn(Ptr, Ptr, Ptr, *const c_int) -> Ptr;
            let create_context = egl!(library, c"eglCreateContext", Create);
            type Buffer = unsafe extern "C" fn(Ptr, Ptr, *const c_int) -> Ptr;
            let create_buffer = egl!(library, c"eglCreatePbufferSurface", Buffer);
            let current = egl!(library, c"eglMakeCurrent", MakeCurrent);

            const NONE: c_int = 0x3038;
            let null = std::ptr::null_mut();
            // SAFETY: EGL's own calls, with lists that end in NONE.
            unsafe {
                let mut display = get_display(null);
                if display.is_null() || initialize(display, null.cast(), null.cast()) == 0 {
                    // No screen here. Mesa can do without one.
                    let platform = get_proc(c"eglGetPlatformDisplayEXT".as_ptr());
                    if platform.is_null() {
                        return Err("there is no graphics display".into());
                    }
                    type Platform = unsafe extern "C" fn(u32, Ptr, *const c_int) -> Ptr;
                    let platform = std::mem::transmute::<Ptr, Platform>(platform);
                    display = platform(0x31dd, null, std::ptr::null());
                    if display.is_null() || initialize(display, null.cast(), null.cast()) == 0 {
                        return Err("the graphics display does not start".into());
                    }
                }
                bind(0x30a0); // OpenGL ES
                // A pixel buffer (3033h: 1), for OpenGL ES 3 (3040h: 40h).
                let wanted = [0x3033, 1, 0x3040, 0x40, NONE];
                let (mut config, mut count) = (null, 0);
                if choose(display, wanted.as_ptr(), &mut config, 1, &mut count) == 0 || count == 0 {
                    return Err("the graphics chip has no OpenGL ES 3".into());
                }
                let context = create_context(display, config, null, [0x3098, 3, NONE].as_ptr());
                if context.is_null() {
                    return Err("the graphics chip has no OpenGL ES 3".into());
                }
                let surface = create_buffer(display, config, [0x3057, 1, 0x3056, 1, NONE].as_ptr());
                let new = Self { display, surface, context, library, get_proc };
                if surface.is_null() || current(display, surface, surface, context) == 0 {
                    return Err("the graphics context cannot be used".into());
                }
                Ok(new)
            }
        }

        pub fn proc(&self, name: &CStr) -> *const c_void {
            // SAFETY: only looks the name up.
            unsafe { (self.get_proc)(name.as_ptr()) }
        }
    }

    impl Drop for Context {
        fn drop(&mut self) {
            // SAFETY: the types are those of the EGL 1.4 headers, and all
            // three were made by `new`.
            unsafe {
                let find = |name: &CStr| dlsym(self.library, name.as_ptr());
                let current = find(c"eglMakeCurrent");
                if !current.is_null() {
                    let none = std::ptr::null_mut();
                    std::mem::transmute::<Ptr, MakeCurrent>(current)(self.display, none, none, none);
                }
                for (name, what) in [(c"eglDestroySurface", self.surface), (c"eglDestroyContext", self.context)] {
                    let f = find(name);
                    if !f.is_null() && !what.is_null() {
                        std::mem::transmute::<Ptr, Destroy>(f)(self.display, what);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
mod own {
    use super::*;

    #[repr(C)]
    struct Class {
        style: u32,
        run: unsafe extern "system" fn(Ptr, u32, usize, isize) -> isize,
        extra: [c_int; 2],
        instance: Ptr,
        icon: Ptr,
        cursor: Ptr,
        brush: Ptr,
        menu: *const c_char,
        name: *const c_char,
    }

    /// PIXELFORMATDESCRIPTOR.
    #[repr(C)]
    struct Pixels {
        size: u16,
        version: u16,
        flags: u32,
        kind: u8,
        colour_bits: u8,
        others: [u8; 13],
        depth_bits: u8,
        stencil_bits: u8,
        rest: [u8; 3],
        masks: [u32; 3],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassA(class: *const Class) -> u16;
        fn DefWindowProcA(window: Ptr, message: u32, w: usize, l: isize) -> isize;
        #[allow(clippy::too_many_arguments)]
        fn CreateWindowExA(
            ex: u32, class: *const c_char, title: *const c_char, style: u32, x: c_int, y: c_int, w: c_int, h: c_int,
            parent: Ptr, menu: Ptr, instance: Ptr, data: Ptr,
        ) -> Ptr;
        fn DestroyWindow(window: Ptr) -> c_int;
        fn GetDC(window: Ptr) -> Ptr;
        fn ReleaseDC(window: Ptr, dc: Ptr) -> c_int;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn ChoosePixelFormat(dc: Ptr, wanted: *const Pixels) -> c_int;
        fn SetPixelFormat(dc: Ptr, format: c_int, wanted: *const Pixels) -> c_int;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const c_char) -> Ptr;
        fn LoadLibraryA(name: *const c_char) -> Ptr;
        fn GetProcAddress(library: Ptr, name: *const c_char) -> Ptr;
    }

    type One = unsafe extern "system" fn(Ptr) -> Ptr;
    type Current = unsafe extern "system" fn(Ptr, Ptr) -> c_int;
    type Find = unsafe extern "system" fn(*const c_char) -> Ptr;

    pub struct Context {
        window: Ptr,
        dc: Ptr,
        context: Ptr,
        library: Ptr,
        find: Find,
        current: Current,
        delete: One,
    }

    impl Context {
        pub fn new() -> Result<Self, String> {
            let null = std::ptr::null_mut();
            // SAFETY: Win32 and WGL calls with the types of their headers.
            // Everything made is in `new` at once, whose drop undoes it.
            unsafe {
                let library = LoadLibraryA(c"opengl32.dll".as_ptr());
                let get = |name: &CStr| {
                    let f = if library.is_null() { null } else { GetProcAddress(library, name.as_ptr()) };
                    if f.is_null() { Err("this PC has no OpenGL") } else { Ok(f) }
                };
                let create = std::mem::transmute::<Ptr, One>(get(c"wglCreateContext")?);
                let delete = std::mem::transmute::<Ptr, One>(get(c"wglDeleteContext")?);
                let current = std::mem::transmute::<Ptr, Current>(get(c"wglMakeCurrent")?);
                let find = std::mem::transmute::<Ptr, Find>(get(c"wglGetProcAddress")?);

                let instance = GetModuleHandleA(std::ptr::null());
                let name = c"ezps drawing".as_ptr();
                // A drawing context of its own (20h). The second time the
                // class is there already.
                RegisterClassA(&Class {
                    style: 0x20,
                    run: DefWindowProcA,
                    extra: [0; 2],
                    instance,
                    icon: null,
                    cursor: null,
                    brush: null,
                    menu: std::ptr::null(),
                    name,
                });
                // A popup window that is never shown.
                let window = CreateWindowExA(0, name, name, 0x8000_0000, 0, 0, 16, 16, null, null, instance, null);
                if window.is_null() {
                    return Err("the graphics window cannot be made".into());
                }
                let dc = GetDC(window);
                let mut new = Self { window, dc, context: null, library, find, current, delete };
                // To a window (4), with OpenGL (20h).
                let wanted = Pixels {
                    size: size_of::<Pixels>() as u16,
                    version: 1,
                    flags: 0x24,
                    kind: 0,
                    colour_bits: 32,
                    others: [0; 13],
                    depth_bits: 0,
                    stencil_bits: 0,
                    rest: [0; 3],
                    masks: [0; 3],
                };
                let format = ChoosePixelFormat(dc, &wanted);
                if format == 0 || SetPixelFormat(dc, format, &wanted) == 0 {
                    return Err("the graphics chip has no fitting picture format".into());
                }
                new.context = create(dc);
                if new.context.is_null() || current(dc, new.context) == 0 {
                    return Err("the graphics context cannot be used".into());
                }
                Ok(new)
            }
        }

        pub fn proc(&self, name: &CStr) -> *const c_void {
            // SAFETY: only looks the name up. The oldest functions are in the
            // library itself; for those WGL answers 0 to 3 or -1.
            unsafe {
                let f = (self.find)(name.as_ptr());
                if (-1..=3).contains(&(f as isize)) { GetProcAddress(self.library, name.as_ptr()) } else { f }
            }
        }
    }

    impl Drop for Context {
        fn drop(&mut self) {
            // SAFETY: made by `new`, and not used after this.
            unsafe {
                if !self.context.is_null() {
                    (self.current)(std::ptr::null_mut(), std::ptr::null_mut());
                    (self.delete)(self.context);
                }
                ReleaseDC(self.window, self.dc);
                DestroyWindow(self.window);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod own {
    use super::*;

    pub struct Context;

    impl Context {
        pub fn new() -> Result<Self, String> {
            Err("there is no graphics acceleration on macOS".into())
        }

        pub fn proc(&self, _: &CStr) -> *const c_void {
            std::ptr::null()
        }
    }
}

pub use own::Context;
