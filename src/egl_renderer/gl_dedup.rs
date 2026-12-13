//! Skips redundant `glUseProgram` calls at the GL loader.
//!
//! On the NVIDIA driver a `glUseProgram` of the program that is already
//! current is not free: measured (`tests/gl_call_cost.rs`) at ~250 ns for the
//! call plus ~800 ns of revalidation on the next draw, about half the cost of
//! a whole blur pass. The renderer re-selects its program on every pass, so
//! the loader hands glow a wrapper that remembers the program bound per
//! thread and EGL context and only forwards changes.
//!
//! The cache is keyed by `eglGetCurrentContext`, invalidated by
//! `glDeleteProgram` of the remembered program, and cleared at the start of
//! every scene render. A lexical frame scope reads the EGL binding once;
//! outside the scope each call queries EGL normally.
//! `TYPHON_GL_DEDUP=off` disables the wrapper.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

static REAL_USE_PROGRAM: AtomicUsize = AtomicUsize::new(0);
static REAL_DELETE_PROGRAM: AtomicUsize = AtomicUsize::new(0);
static GET_CURRENT_CONTEXT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct Bound {
    context: usize,
    program: u32,
    valid: bool,
}

thread_local! {
    static FRAME_CONTEXT: Cell<Option<usize>> = const { Cell::new(None) };
    static BOUND: Cell<Bound> = const {
        Cell::new(Bound {
            context: 0,
            program: 0,
            valid: false,
        })
    };
}

fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("TYPHON_GL_DEDUP").map_or(true, |value| value != "off"))
}

/// Records `eglGetCurrentContext`; without it the wrapper stays off.
pub(crate) fn set_get_current_context(function: Option<*const c_void>) {
    if let Some(function) = function.filter(|function| !function.is_null()) {
        GET_CURRENT_CONTEXT.store(function as usize, Ordering::Release);
    }
}

/// Forgets the remembered program on this thread.
pub(crate) fn reset_thread() {
    BOUND.with(|bound| {
        bound.set(Bound {
            context: 0,
            program: 0,
            valid: false,
        })
    });
}

fn query_current_context() -> usize {
    let function = GET_CURRENT_CONTEXT.load(Ordering::Acquire);
    if function == 0 {
        return 0;
    }
    // SAFETY: stored from eglGetProcAddress("eglGetCurrentContext").
    let get: extern "system" fn() -> *mut c_void = unsafe { std::mem::transmute(function) };
    get() as usize
}

/// Scene execution never switches EGL contexts. Cache the driver's actual
/// binding for this lexical scope only; outside it, query EGL normally.
/// Non-Send guard ensures invalidation happens on the owning thread.
pub(crate) struct FrameContextScope {
    _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub(crate) fn begin_frame_context() -> FrameContextScope {
    reset_thread();
    let context = if enabled() {
        query_current_context()
    } else {
        0
    };
    FRAME_CONTEXT.with(|slot| slot.set((context != 0).then_some(context)));
    FrameContextScope {
        _not_send: std::marker::PhantomData,
    }
}

impl Drop for FrameContextScope {
    fn drop(&mut self) {
        FRAME_CONTEXT.with(|slot| slot.set(None));
        reset_thread();
    }
}

fn current_context() -> usize {
    FRAME_CONTEXT
        .with(Cell::get)
        .unwrap_or_else(query_current_context)
}

/// The frame scope excludes EGL context changes. Outside it, query GL.
pub(crate) fn frame_bound_program() -> Option<u32> {
    FRAME_CONTEXT.with(Cell::get).and_then(|context| {
        BOUND.with(|bound| {
            let bound = bound.get();
            (bound.valid && bound.context == context).then_some(bound.program)
        })
    })
}

extern "system" fn use_program(program: u32) {
    let context = current_context();
    let skip = BOUND.with(|bound| {
        let current = bound.get();
        context != 0 && current.valid && current.context == context && current.program == program
    });
    if skip {
        return;
    }
    // SAFETY: stored from the loader for glUseProgram.
    let real: extern "system" fn(u32) =
        unsafe { std::mem::transmute(REAL_USE_PROGRAM.load(Ordering::Acquire)) };
    real(program);
    BOUND.with(|bound| {
        bound.set(Bound {
            context,
            program,
            valid: true,
        })
    });
}

extern "system" fn delete_program(program: u32) {
    BOUND.with(|bound| {
        if bound.get().program == program {
            reset_thread();
        }
    });
    // SAFETY: stored from the loader for glDeleteProgram.
    let real: extern "system" fn(u32) =
        unsafe { std::mem::transmute(REAL_DELETE_PROGRAM.load(Ordering::Acquire)) };
    real(program);
}

/// Returns the wrapper for the deduplicated entry points, `real` otherwise.
pub(crate) fn wrap(name: &str, real: *const c_void) -> *const c_void {
    if real.is_null() || !enabled() || GET_CURRENT_CONTEXT.load(Ordering::Acquire) == 0 {
        return real;
    }
    match name {
        "glUseProgram" => {
            REAL_USE_PROGRAM.store(real as usize, Ordering::Release);
            use_program as *const c_void
        }
        "glDeleteProgram" => {
            REAL_DELETE_PROGRAM.store(real as usize, Ordering::Release);
            delete_program as *const c_void
        }
        _ => real,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_context_scope_invalidates_binding_when_dropped() {
        FRAME_CONTEXT.with(|slot| slot.set(Some(123)));
        BOUND.with(|bound| {
            bound.set(Bound {
                context: 123,
                program: 7,
                valid: true,
            })
        });
        let scope = FrameContextScope {
            _not_send: std::marker::PhantomData,
        };
        assert_eq!(current_context(), 123);
        assert_eq!(frame_bound_program(), Some(7));
        reset_thread();
        assert_eq!(frame_bound_program(), None);
        drop(scope);
        assert_eq!(FRAME_CONTEXT.with(Cell::get), None);
        assert_eq!(frame_bound_program(), None);
        assert!(!BOUND.with(Cell::get).valid);
    }
}
