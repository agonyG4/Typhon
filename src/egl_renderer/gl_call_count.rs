//! Diagnostic GL call counter for the native renderer.
//!
//! `TYPHON_GL_CALL_COUNT=/path/file` wraps every GL entry point glow loads
//! in a 26-byte x86-64 trampoline that bumps a per-function counter and
//! tail-jumps to the driver. A background thread appends one line per second
//! (`<realtime_ns> name=count ...`, cumulative, non-zero only) so a bench can
//! turn windows into calls per frame. The driver's CPU time has no symbols
//! and no callers in perf; this names the calls behind it. Without the
//! variable nothing is wrapped.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

struct Counter {
    name: String,
    count: Box<AtomicU64>,
}

struct Registry {
    counters: std::sync::Mutex<Vec<&'static Counter>>,
}

fn registry() -> Option<&'static Registry> {
    static REGISTRY: OnceLock<Option<Registry>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| {
            let path = std::env::var_os("TYPHON_GL_CALL_COUNT")?;
            if !cfg!(target_arch = "x86_64") {
                eprintln!("TYPHON_GL_CALL_COUNT: only supported on x86_64");
                return None;
            }
            let registry = Registry {
                counters: std::sync::Mutex::new(Vec::new()),
            };
            std::thread::Builder::new()
                .name("typhon-glcount".into())
                .spawn(move || dump_loop(std::path::PathBuf::from(path)))
                .ok()?;
            Some(registry)
        })
        .as_ref()
}

fn dump_loop(path: std::path::PathBuf) {
    use std::io::Write;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        eprintln!("TYPHON_GL_CALL_COUNT: cannot open {}", path.display());
        return;
    };
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let Some(registry) = registry() else { return };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let mut line = now.to_string();
        if let Ok(counters) = registry.counters.lock() {
            for counter in counters.iter() {
                let count = counter.count.load(Ordering::Relaxed);
                if count > 0 {
                    line.push_str(&format!(" {}={count}", counter.name));
                }
            }
        }
        line.push('\n');
        let _ = file.write_all(line.as_bytes());
    }
}

/// Wraps `real` in a counting trampoline when counting is enabled; returns
/// `real` unchanged otherwise (or when the trampoline cannot be built).
pub(crate) fn wrap(name: &str, real: *const c_void) -> *const c_void {
    if real.is_null() {
        return real;
    }
    let Some(registry) = registry() else {
        return real;
    };
    let counter: &'static Counter = Box::leak(Box::new(Counter {
        name: name.to_owned(),
        count: Box::new(AtomicU64::new(0)),
    }));
    let Some(stub) = build_stub(
        counter.count.as_ref() as *const AtomicU64 as u64,
        real as u64,
    ) else {
        return real;
    };
    if let Ok(mut counters) = registry.counters.lock() {
        counters.push(counter);
    }
    stub
}

/// movabs rax, counter; lock inc qword [rax]; movabs rax, real; jmp rax.
/// GL entry points are not variadic, so rax is free at entry.
fn build_stub(counter: u64, real: u64) -> Option<*const c_void> {
    let mut code = Vec::with_capacity(26);
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&counter.to_le_bytes());
    code.extend_from_slice(&[0xf0, 0x48, 0xff, 0x00]);
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&real.to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]);
    unsafe {
        let page = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if page == libc::MAP_FAILED {
            return None;
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len());
        if libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) != 0 {
            libc::munmap(page, 4096);
            return None;
        }
        Some(page.cast_const())
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    extern "C" fn mix(a: u64, b: u32, c: f32, d: *const u8) -> u64 {
        a.wrapping_mul(3) + u64::from(b) + c as u64 + d as u64
    }

    #[test]
    fn trampoline_counts_and_forwards_arguments() {
        let count = Box::leak(Box::new(AtomicU64::new(0)));
        let stub = build_stub(
            count as *const AtomicU64 as u64,
            mix as *const () as usize as u64,
        )
        .unwrap();
        let call: extern "C" fn(u64, u32, f32, *const u8) -> u64 =
            unsafe { std::mem::transmute(stub) };
        assert_eq!(
            call(5, 7, 2.0, 0x10 as *const u8),
            mix(5, 7, 2.0, 0x10 as *const u8)
        );
        assert_eq!(call(1, 1, 1.0, std::ptr::null()), 5);
        assert_eq!(count.load(Ordering::Relaxed), 2);
    }
}
