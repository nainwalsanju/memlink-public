"""Run a fixed linear model with real CUDA device memory and a PTX kernel."""

import ctypes as c
import json
import os
from pathlib import Path
import time
import uuid


KERNEL = b"""
.version 6.4
.target sm_50
.address_size 64

.visible .entry infer(
    .param .u64 inputs,
    .param .u64 weights,
    .param .u64 scores
) {
    .reg .b32 %lane;
    .reg .b64 %in, %w, %out, %offset;
    .reg .f32 %x<4>, %a<4>, %score;
    ld.param.u64 %in, [inputs];
    ld.param.u64 %w, [weights];
    ld.param.u64 %out, [scores];
    mov.u32 %lane, %tid.x;
    mul.wide.u32 %offset, %lane, 16;
    add.u64 %in, %in, %offset;
    ld.global.v4.f32 {%x0, %x1, %x2, %x3}, [%in];
    ld.global.v4.f32 {%a0, %a1, %a2, %a3}, [%w];
    mul.rn.f32 %score, %x0, %a0;
    fma.rn.f32 %score, %x1, %a1, %score;
    fma.rn.f32 %score, %x2, %a2, %score;
    fma.rn.f32 %score, %x3, %a3, %score;
    mul.wide.u32 %offset, %lane, 4;
    add.u64 %out, %out, %offset;
    st.global.f32 [%out], %score;
    ret;
}
"""


def main():
    started = time.monotonic()
    driver = c.CDLL("libcuda.so.1")

    def call(name, *args):
        status = getattr(driver, name)(*args)
        if status:
            raise RuntimeError(f"{name} returned CUDA error {status}")

    call("cuInit", 0)
    count, device, version = c.c_int(), c.c_int(), c.c_int()
    call("cuDeviceGetCount", c.byref(count))
    assert count.value == 1, "the worker must expose exactly the selected GPU"
    call("cuDeviceGet", c.byref(device), 0)
    device_uuid, name = (c.c_ubyte * 16)(), c.create_string_buffer(128)
    call("cuDeviceGetUuid", c.byref(device_uuid), device)
    call("cuDeviceGetName", name, len(name), device)
    call("cuDriverGetVersion", c.byref(version))
    assert f"GPU-{uuid.UUID(bytes=bytes(device_uuid))}".lower() == os.environ["CUDA_VISIBLE_DEVICES"].lower()

    rows = [(index, 2, 4, -1) for index in range(-64, 64)]
    weights = (2, -1, 0.5, 4)
    features = (c.c_float * (len(rows) * len(weights)))(*(value for row in rows for value in row))
    coefficients = (c.c_float * len(weights))(*weights)
    result = (c.c_float * len(rows))()
    context, module, kernel = c.c_void_p(), c.c_void_p(), c.c_void_p()
    call("cuCtxCreate_v2", c.byref(context), 0, device)
    try:
        device_buffers = [c.c_uint64() for _ in range(3)]
        for buffer, array in zip(device_buffers, (features, coefficients, result)):
            call("cuMemAlloc_v2", c.byref(buffer), c.c_size_t(c.sizeof(array)))
        for buffer, array in zip(device_buffers, (features, coefficients)):
            call("cuMemcpyHtoD_v2", buffer, array, c.c_size_t(c.sizeof(array)))
        call("cuModuleLoadData", c.byref(module), KERNEL)
        call("cuModuleGetFunction", c.byref(kernel), module, b"infer")
        params = (c.c_void_p * 3)(*(c.addressof(buffer) for buffer in device_buffers))
        call("cuLaunchKernel", kernel, 1, 1, 1, len(rows), 1, 1, 0, None, params, None)
        call("cuCtxSynchronize")
        call("cuMemcpyDtoH_v2", result, device_buffers[2], c.c_size_t(c.sizeof(result)))
    finally:
        call("cuCtxDestroy_v2", context)

    expected = [sum(value * weight for value, weight in zip(row, weights)) for row in rows]
    assert list(result) == expected, "CUDA scores differ from the CPU reference"
    report = {
        "gpu": name.value.decode(),
        "cuda_driver_version": version.value,
        "rows_verified": len(rows),
        "positive_predictions": sum(score >= 0 for score in result),
        "elapsed_ms": round((time.monotonic() - started) * 1000),
    }
    Path("cuda.json").write_text(json.dumps(report) + "\n")


if __name__ == "__main__":
    main()
