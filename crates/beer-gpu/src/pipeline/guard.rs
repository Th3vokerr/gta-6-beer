//! The compiler guard for Radeon cards (`crate::vendor`): AMD's shader
//! compiler (`amdxc64.dll`) has crashed on a read near address zero while
//! making some of the title's pipelines. Under the guard that one fault
//! becomes a refused pipeline (`E_FAIL`), which the caller already handles
//! like any refusal, and an error line names the pipeline. Any other fault
//! goes on as before. Only the driver call is inside the frame
//! (`d3d12ma/seh_guard.c`); on another card every pipeline is made directly.

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Result;

/// `CreateComputePipelineState`, under the guard on a Radeon card.
///
/// # Safety
/// As the D3D12 call: the description points at live data.
pub(crate) unsafe fn compute(
    device: &ID3D12Device,
    desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
    name: &str,
) -> Result<ID3D12PipelineState> {
    #[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
    if crate::vendor::policy().compiler_guard {
        // SAFETY: as this function's.
        return unsafe { native::compute(device, desc, name) };
    }
    let _ = name;
    // SAFETY: as this function's.
    unsafe { device.CreateComputePipelineState(desc) }
}

/// `CreateGraphicsPipelineState`, under the guard on a Radeon card.
///
/// # Safety
/// As the D3D12 call: the description points at live data.
pub(crate) unsafe fn graphics(
    device: &ID3D12Device,
    desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    name: &str,
) -> Result<ID3D12PipelineState> {
    #[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
    if crate::vendor::policy().compiler_guard {
        // SAFETY: as this function's.
        return unsafe { native::graphics(device, desc, name) };
    }
    let _ = name;
    // SAFETY: as this function's.
    unsafe { device.CreateGraphicsPipelineState(desc) }
}

/// `CreatePipelineState` from a subobject stream, under the guard on a
/// Radeon card.
///
/// # Safety
/// As the D3D12 call: the stream holds whole subobjects pointing at live data.
pub(crate) unsafe fn stream(
    device: &ID3D12Device2,
    desc: &D3D12_PIPELINE_STATE_STREAM_DESC,
    name: &str,
) -> Result<ID3D12PipelineState> {
    #[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
    if crate::vendor::policy().compiler_guard {
        // SAFETY: as this function's.
        return unsafe { native::stream(device, desc, name) };
    }
    let _ = name;
    // SAFETY: as this function's.
    unsafe { device.CreatePipelineState(desc) }
}

#[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
mod native {
    use std::ffi::c_void;

    use windows::Win32::Foundation::E_POINTER;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::{GUID, HRESULT, Interface, Result};

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Fault {
        instruction: usize,
        module_base: usize,
        read_address: usize,
    }

    unsafe extern "C" {
        fn beer_guard_compute(
            device: *mut c_void,
            desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
            iid: *const GUID,
            out: *mut *mut c_void,
            fault: *mut Fault,
        ) -> HRESULT;
        fn beer_guard_graphics(
            device: *mut c_void,
            desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC,
            iid: *const GUID,
            out: *mut *mut c_void,
            fault: *mut Fault,
        ) -> HRESULT;
        fn beer_guard_stream(
            device: *mut c_void,
            desc: *const D3D12_PIPELINE_STATE_STREAM_DESC,
            iid: *const GUID,
            out: *mut *mut c_void,
            fault: *mut Fault,
        ) -> HRESULT;
    }

    pub(super) unsafe fn compute(
        device: &ID3D12Device,
        desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
        name: &str,
    ) -> Result<ID3D12PipelineState> {
        let (mut out, mut fault) = (std::ptr::null_mut(), Fault::default());
        // SAFETY: the device's own interface, the caller's live description,
        // and the pipeline's IID; the frame makes one synchronous call.
        let hr = unsafe { beer_guard_compute(device.as_raw(), desc, &ID3D12PipelineState::IID, &mut out, &mut fault) };
        // SAFETY: the call asked for ID3D12PipelineState.
        unsafe { finish(hr, out, &fault, name, "compute") }
    }

    pub(super) unsafe fn graphics(
        device: &ID3D12Device,
        desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
        name: &str,
    ) -> Result<ID3D12PipelineState> {
        let (mut out, mut fault) = (std::ptr::null_mut(), Fault::default());
        // SAFETY: as in `compute`.
        let hr = unsafe { beer_guard_graphics(device.as_raw(), desc, &ID3D12PipelineState::IID, &mut out, &mut fault) };
        // SAFETY: as in `compute`.
        unsafe { finish(hr, out, &fault, name, "graphics") }
    }

    pub(super) unsafe fn stream(
        device: &ID3D12Device2,
        desc: &D3D12_PIPELINE_STATE_STREAM_DESC,
        name: &str,
    ) -> Result<ID3D12PipelineState> {
        let (mut out, mut fault) = (std::ptr::null_mut(), Fault::default());
        // SAFETY: as in `compute`.
        let hr = unsafe { beer_guard_stream(device.as_raw(), desc, &ID3D12PipelineState::IID, &mut out, &mut fault) };
        // SAFETY: as in `compute`.
        unsafe { finish(hr, out, &fault, name, "stream") }
    }

    /// The pipeline, or the call's own failure; a caught fault is logged.
    ///
    /// # Safety
    /// `out` is what a successful call for ID3D12PipelineState returned.
    pub(super) unsafe fn finish(
        hr: HRESULT,
        out: *mut c_void,
        fault: &Fault,
        name: &str,
        kind: &str,
    ) -> Result<ID3D12PipelineState> {
        if fault.module_base != 0 {
            tracing::error!(
                pipeline = name,
                kind,
                at = %format_args!("amdxc64.dll+{:#x}", fault.instruction - fault.module_base),
                read = %format_args!("{:#x}", fault.read_address),
                "host pipeline: AMD's shader compiler crashed making it; caught by the compiler guard, the pipeline \
                 is refused (BEER_COMPILER_GUARD=0 turns the guard off)"
            );
        }
        hr.ok()?;
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: a successful call returned the asked interface, owned now.
        Ok(unsafe { ID3D12PipelineState::from_raw(out) })
    }

    #[cfg(test)]
    mod tests {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
        use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, HMODULE};
        use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

        use super::{Fault, finish};

        #[test]
        fn a_failed_call_keeps_its_hresult_and_makes_no_pipeline() {
            for hr in [E_FAIL, E_INVALIDARG, E_OUTOFMEMORY] {
                // SAFETY: a failure needs no interface.
                let result = unsafe { finish(hr, std::ptr::null_mut(), &Fault::default(), "test", "compute") };
                assert_eq!(result.unwrap_err().code(), hr);
            }
        }

        #[test]
        fn only_a_near_zero_read_inside_the_compiler_is_caught() {
            unsafe extern "C" {
                fn beer_compiler_filter(record: *const EXCEPTION_RECORD, compiler: HMODULE, fault: *mut Fault) -> i32;
            }
            // The test's own image stands in for the compiler: no real fault,
            // driver or device is needed.
            // SAFETY: plain module lookups.
            let image = unsafe { GetModuleHandleW(std::ptr::null()) };
            assert!(!image.is_null());
            let other = unsafe { GetModuleHandleW(windows::core::w!("ntdll.dll").as_ptr()) };
            assert!(!other.is_null() && other != image);
            let caught = |r: &EXCEPTION_RECORD, module: HMODULE| {
                let mut fault = Fault::default();
                // SAFETY: the filter only reads the record.
                unsafe { beer_compiler_filter(r, module, &mut fault) == 1 }
            };
            // SAFETY: integers and pointers only.
            let mut r: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
            r.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
            r.ExceptionAddress = image.cast();
            r.NumberParameters = 2;
            r.ExceptionInformation[1] = 8;
            assert!(caught(&r, image));
            assert!(!caught(&r, std::ptr::null_mut()));
            assert!(!caught(&r, other));
            for op in [1, 8] {
                r.ExceptionInformation[0] = op; // a write, an execution
                assert!(!caught(&r, image));
            }
            r.ExceptionInformation[0] = 0;
            r.ExceptionInformation[1] = 0x10000;
            assert!(!caught(&r, image));
            r.ExceptionInformation[1] = 8;
            r.ExceptionFlags = 1;
            assert!(!caught(&r, image));
            r.ExceptionFlags = 0;
            r.NumberParameters = 1;
            assert!(!caught(&r, image));
            r.NumberParameters = 2;
            r.ExceptionCode = 0xe06d7363u32 as i32; // a C++ exception
            assert!(!caught(&r, image));
        }
    }
}
