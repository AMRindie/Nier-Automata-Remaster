"""Compiles replacement shaders the way the bridge will, and reports errors.

    python -I tools/check_shaders.py pack/shaders/*.hlsl

Each file is compiled as `main`, `ps_5_0`, with the system's d3dcompiler_47.
A shader that fails here would be skipped by the bridge at run time (the
game's own shader runs instead), so check before launching the game.
"""
import ctypes
import glob
import sys

OPTIMIZATION_LEVEL3 = 1 << 15


class Blob(ctypes.Structure):
    pass


def blob_bytes(blob):
    # ID3DBlob vtable: QueryInterface, AddRef, Release, GetBufferPointer, GetBufferSize
    vtable = ctypes.cast(ctypes.cast(blob, ctypes.POINTER(ctypes.c_void_p))[0], ctypes.POINTER(ctypes.c_void_p))
    pointer = ctypes.WINFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p)(vtable[3])(blob)
    size = ctypes.WINFUNCTYPE(ctypes.c_size_t, ctypes.c_void_p)(vtable[4])(blob)
    return ctypes.string_at(pointer, size)


def main():
    compiler = ctypes.WinDLL("d3dcompiler_47.dll")
    compiler.D3DCompile.argtypes = [
        ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p,
        ctypes.c_uint, ctypes.c_uint, ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_void_p),
    ]
    compiler.D3DCompile.restype = ctypes.c_long
    paths = [p for pattern in sys.argv[1:] for p in sorted(glob.glob(pattern))]
    if not paths:
        sys.exit("no shader files given")
    failed = 0
    for path in paths:
        source = open(path, "rb").read()
        code, errors = ctypes.c_void_p(), ctypes.c_void_p()
        result = compiler.D3DCompile(
            source, len(source), path.encode(), None, None, b"main", b"ps_5_0", OPTIMIZATION_LEVEL3, 0, ctypes.byref(code), ctypes.byref(errors)
        )
        messages = blob_bytes(errors).decode(errors="replace").strip() if errors else ""
        if result < 0:
            failed += 1
            print(f"{path}: FAILED\n{messages}")
        else:
            print(f"{path}: ok, {len(blob_bytes(code))} bytes" + (f"\n{messages}" if messages else ""))
    sys.exit(1 if failed else 0)


main()
