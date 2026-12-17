// The compiler guard for Radeon cards (`src/pipeline/guard.rs`): one D3D12
// pipeline creation inside a structured exception frame. The frame stays in
// plain C so that no exception ever unwinds through Rust.
#define COBJMACROS
#include <windows.h>
#include <d3d12.h>
#include <stdint.h>

typedef struct BeerCompilerFault {
    uintptr_t instruction;
    uintptr_t module_base;
    uintptr_t read_address;
} BeerCompilerFault;

// Only a read near address zero by code inside AMD's shader compiler image is
// caught. A write, an execution, a noncontinuable exception or a fault in any
// other module goes on to Windows as before. The tests call it with made-up
// records.
int beer_compiler_filter(const EXCEPTION_RECORD *record, HMODULE compiler, BeerCompilerFault *fault) {
    MEMORY_BASIC_INFORMATION region;
    if (!compiler || !record || record->ExceptionCode != EXCEPTION_ACCESS_VIOLATION ||
        record->ExceptionFlags != 0 || record->NumberParameters < 2 ||
        record->ExceptionInformation[0] != 0 || record->ExceptionInformation[1] >= 0x10000 ||
        !VirtualQuery(record->ExceptionAddress, &region, sizeof(region)) ||
        region.Type != MEM_IMAGE || region.AllocationBase != (void *)compiler) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    fault->instruction = (uintptr_t)record->ExceptionAddress;
    fault->module_base = (uintptr_t)compiler;
    fault->read_address = record->ExceptionInformation[1];
    return EXCEPTION_EXECUTE_HANDLER;
}

// The compiler's module is looked up only on a fault (the driver may load it
// during the first creation); its reference count is left alone.
static int filter(EXCEPTION_POINTERS *ep, BeerCompilerFault *fault) {
    if (ep->ExceptionRecord->ExceptionCode != EXCEPTION_ACCESS_VIOLATION)
        return EXCEPTION_CONTINUE_SEARCH;
    return beer_compiler_filter(ep->ExceptionRecord, GetModuleHandleW(L"amdxc64.dll"), fault);
}

#define GUARDED_CREATE(name, device_type, desc_type, method)                     \
    HRESULT name(device_type *device, const desc_type *desc, REFIID iid,        \
                 void **out, BeerCompilerFault *fault) {                        \
        __try {                                                                \
            return method(device, desc, iid, out);                             \
        } __except (filter(GetExceptionInformation(), fault)) {               \
            *out = NULL;                                                       \
            return E_FAIL;                                                     \
        }                                                                      \
    }

GUARDED_CREATE(beer_guard_compute, ID3D12Device, D3D12_COMPUTE_PIPELINE_STATE_DESC,
               ID3D12Device_CreateComputePipelineState)
GUARDED_CREATE(beer_guard_graphics, ID3D12Device, D3D12_GRAPHICS_PIPELINE_STATE_DESC,
               ID3D12Device_CreateGraphicsPipelineState)
GUARDED_CREATE(beer_guard_stream, ID3D12Device2, D3D12_PIPELINE_STATE_STREAM_DESC,
               ID3D12Device2_CreatePipelineState)
