//! Owns the qualification process's surfaceless GLES context.
//! The production compositor will provide its existing EGLDisplay instead.
use std::{ffi::c_void, fs::OpenOptions, os::fd::AsRawFd, ptr};

type Handle = *mut c_void;

#[link(name = "gbm")]
unsafe extern "C" {
    fn gbm_create_device(fd: i32) -> Handle;
    fn gbm_device_destroy(device: Handle);
}

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetPlatformDisplay(platform: u32, native: Handle, attrs: *const isize) -> Handle;
    fn eglInitialize(display: Handle, major: *mut i32, minor: *mut i32) -> u32;
    fn eglBindAPI(api: u32) -> u32;
    fn eglChooseConfig(
        display: Handle,
        attrs: *const i32,
        config: *mut Handle,
        size: i32,
        count: *mut i32,
    ) -> u32;
    fn eglCreateContext(
        display: Handle,
        config: Handle,
        share: Handle,
        attrs: *const i32,
    ) -> Handle;
    fn eglMakeCurrent(display: Handle, draw: Handle, read: Handle, context: Handle) -> u32;
    fn eglDestroyContext(display: Handle, context: Handle) -> u32;
    fn eglTerminate(display: Handle) -> u32;
}

#[link(name = "GLESv2")]
unsafe extern "C" {
    fn glIsTexture(texture: u32) -> u8;
}

pub struct Context {
    _render_node: std::fs::File,
    gbm: Handle,
    display: Handle,
    context: Handle,
    initialized: bool,
}

impl Context {
    pub fn new() -> Result<Self, String> {
        let path = std::env::var_os("TYPHON_WALLPAPER_RENDER_NODE")
            .unwrap_or_else(|| "/dev/dri/renderD128".into());
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        let mut this = Self {
            _render_node: file,
            gbm: ptr::null_mut(),
            display: ptr::null_mut(),
            context: ptr::null_mut(),
            initialized: false,
        };
        unsafe {
            this.gbm = gbm_create_device(this._render_node.as_raw_fd());
            if this.gbm.is_null() {
                return Err("gbm_create_device failed".into());
            }
            this.display = eglGetPlatformDisplay(0x31d7, this.gbm, ptr::null());
            if this.display.is_null() {
                return Err("eglGetPlatformDisplay failed".into());
            }
            let (mut major, mut minor) = (0, 0);
            if eglInitialize(this.display, &mut major, &mut minor) == 0 {
                return Err("eglInitialize failed".into());
            }
            this.initialized = true;
            if eglBindAPI(0x30a0) == 0 {
                return Err("eglBindAPI failed".into());
            }
            let mut config = ptr::null_mut();
            let mut count = 0;
            let attrs = [0x3033, 0, 0x3040, 4, 0x3038];
            if eglChooseConfig(this.display, attrs.as_ptr(), &mut config, 1, &mut count) == 0
                || count == 0
            {
                return Err("eglChooseConfig failed".into());
            }
            this.context = eglCreateContext(
                this.display,
                config,
                ptr::null_mut(),
                [0x3098, 2, 0x3038].as_ptr(),
            );
            if this.context.is_null() {
                return Err("eglCreateContext failed".into());
            }
            if eglMakeCurrent(this.display, ptr::null_mut(), ptr::null_mut(), this.context) == 0 {
                return Err("eglMakeCurrent failed".into());
            }
            eprintln!("EGL {major}.{minor}: surfaceless context ready");
        }
        Ok(this)
    }

    pub fn display(&self) -> Handle {
        self.display
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            if !self.context.is_null() {
                eglMakeCurrent(
                    self.display,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                eglDestroyContext(self.display, self.context);
            }
            if self.initialized {
                eglTerminate(self.display);
            }
            if !self.gbm.is_null() {
                gbm_device_destroy(self.gbm);
            }
        }
    }
}

pub fn is_texture(id: u32) -> bool {
    id != 0 && unsafe { glIsTexture(id) != 0 }
}
