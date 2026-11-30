use super::*;

#[derive(Clone, Copy)]
pub(super) enum TimestampPath {
    ExtDisjoint(QueryTargetFunction),
    DesktopCore(QueryTargetFunction),
}

impl TimestampPath {
    pub(super) fn uses_disjoint(self) -> bool {
        match self {
            Self::ExtDisjoint(query_target) => {
                query_target.target == GL_TIMESTAMP_EXT
                    && query_target.pname == GL_QUERY_COUNTER_BITS_EXT
            }
            Self::DesktopCore(query_target) => {
                debug_assert_eq!(query_target.target, glow::TIMESTAMP);
                false
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TimestampQueryPath {
    Ext,
    Core,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TimestampCapabilityInfo {
    pub(super) embedded: bool,
    pub(super) major: u32,
    pub(super) minor: u32,
    pub(super) has_ext: bool,
    pub(super) has_arb: bool,
}

type GetQueryiv = unsafe extern "system" fn(u32, u32, *mut i32);

pub(super) const GL_TIMESTAMP_EXT: u32 = 0x8e28;
pub(super) const GL_QUERY_COUNTER_BITS_EXT: u32 = 0x8864;

#[cfg(test)]
pub(super) unsafe extern "system" fn test_queryiv(_target: u32, _pname: u32, _params: *mut i32) {}

#[derive(Clone, Copy)]
pub(super) struct QueryTargetFunction {
    pub(super) function: GetQueryiv,
    pub(super) target: u32,
    pub(super) pname: u32,
}

#[derive(Clone, Copy, Default)]
pub(super) struct QueryTargetFunctions {
    core: Option<QueryTargetFunction>,
    ext: Option<QueryTargetFunction>,
}

impl QueryTargetFunctions {
    pub(super) fn load_with(mut load: impl FnMut(&str) -> Option<*const c_void>) -> Self {
        Self {
            core: load_queryiv(&mut load, "glGetQueryiv").map(|function| QueryTargetFunction {
                function,
                target: glow::TIMESTAMP,
                pname: glow::QUERY_COUNTER_BITS,
            }),
            ext: load_queryiv(&mut load, "glGetQueryivEXT").map(|function| QueryTargetFunction {
                function,
                target: GL_TIMESTAMP_EXT,
                pname: GL_QUERY_COUNTER_BITS_EXT,
            }),
        }
    }

    fn function_for(self, path: TimestampQueryPath) -> Option<QueryTargetFunction> {
        match path {
            TimestampQueryPath::Core => self.core,
            TimestampQueryPath::Ext => self.ext,
        }
    }

    pub(super) fn counter_bits(self, path: TimestampQueryPath) -> Result<i32, &'static str> {
        let Some(queryiv) = self.function_for(path) else {
            return Err("timestamp-query-counter-function-unavailable");
        };
        let mut counter_bits = 0;
        // SAFETY: the pointer was loaded by its exact EGL symbol name and the
        // arguments use the target/pname pair specified by the selected path.
        unsafe { (queryiv.function)(queryiv.target, queryiv.pname, &mut counter_bits) };
        Ok(counter_bits)
    }
}

fn load_queryiv(
    load: &mut impl FnMut(&str) -> Option<*const c_void>,
    name: &str,
) -> Option<GetQueryiv> {
    let symbol = load(name).filter(|symbol| !symbol.is_null())?;
    // SAFETY: the EGL proc-address loader returned the address for this exact
    // GL entry point, whose ABI and signature are fixed by GLES/OpenGL.
    Some(unsafe { std::mem::transmute::<*const c_void, GetQueryiv>(symbol) })
}

pub(super) fn select_timestamp_path(
    info: TimestampCapabilityInfo,
    functions: QueryTargetFunctions,
) -> Result<TimestampQueryPath, &'static str> {
    let desktop_core_or_arb =
        !info.embedded && (info.major > 3 || (info.major == 3 && info.minor >= 3) || info.has_arb);
    let path = if desktop_core_or_arb && functions.core.is_some() {
        TimestampQueryPath::Core
    } else if info.has_ext && functions.ext.is_some() {
        TimestampQueryPath::Ext
    } else if desktop_core_or_arb || info.has_ext {
        return Err("timestamp-query-counter-function-unavailable");
    } else {
        return Err("timestamp-query-unavailable");
    };
    if functions.counter_bits(path)? <= 0 {
        return Err("timestamp-query-counter-unavailable");
    }
    Ok(path)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct QueryPair {
    pub(super) start: glow::Query,
    pub(super) end: glow::Query,
}

pub(super) fn timestamp_path(
    gl: &glow::Context,
    functions: QueryTargetFunctions,
) -> Result<TimestampPath, &'static str> {
    let path = select_timestamp_path(timestamp_capability_info(gl), functions)?;
    let query_target = functions
        .function_for(path)
        .ok_or("timestamp-query-counter-function-unavailable")?;
    Ok(match path {
        TimestampQueryPath::Ext => TimestampPath::ExtDisjoint(query_target),
        TimestampQueryPath::Core => TimestampPath::DesktopCore(query_target),
    })
}

fn timestamp_capability_info(gl: &glow::Context) -> TimestampCapabilityInfo {
    let extensions = gl.supported_extensions();
    let version = gl.version();
    TimestampCapabilityInfo {
        embedded: version.is_embedded,
        major: version.major,
        minor: version.minor,
        has_ext: extensions.contains("GL_EXT_disjoint_timer_query"),
        has_arb: extensions.contains("GL_ARB_timer_query"),
    }
}

pub(super) fn gpu_disjoint(gl: &glow::Context) -> bool {
    unsafe { gl.get_parameter_i32(GPU_DISJOINT_EXT) != 0 }
}

pub(super) fn delete_query_pairs(gl: &glow::Context, queries: &mut Vec<QueryPair>) {
    for pair in queries.drain(..) {
        unsafe {
            gl.delete_query(pair.start);
            gl.delete_query(pair.end);
        }
        for _ in 0..2 {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::QueryObject,
                None,
            );
        }
    }
}

pub(super) fn create_query_pairs(
    gl: &glow::Context,
    span_capacity: usize,
) -> Result<Vec<QueryPair>, ()> {
    let query_capacity = query_object_capacity(span_capacity).ok_or(())?;
    let mut queries = Vec::with_capacity(query_capacity / 2);
    for _ in 0..span_capacity {
        let start = match unsafe { gl.create_query() } {
            Ok(start) => start,
            Err(_) => {
                delete_query_pairs(gl, &mut queries);
                return Err(());
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::QueryObject,
            None,
        );
        let end = match unsafe { gl.create_query() } {
            Ok(end) => end,
            Err(_) => {
                unsafe { gl.delete_query(start) };
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::QueryObject,
                    None,
                );
                delete_query_pairs(gl, &mut queries);
                return Err(());
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::QueryObject,
            None,
        );
        queries.push(QueryPair { start, end });
    }
    Ok(queries)
}
