"""Disassemble a DXBC shader with the system d3dcompiler_47.dll.

usage: python -I disasm.py <shader> [out.txt]
"""
import ctypes
import sys
from ctypes import POINTER, c_size_t, c_uint, c_void_p, c_char_p


def disassemble(data: bytes) -> str:
    d3dc = ctypes.WinDLL("d3dcompiler_47.dll")
    fn = d3dc.D3DDisassemble
    fn.argtypes = [c_void_p, c_size_t, c_uint, c_char_p, POINTER(c_void_p)]
    fn.restype = ctypes.c_long
    blob = c_void_p()
    buf = ctypes.create_string_buffer(data, len(data))
    hr = fn(buf, len(data), 0, None, ctypes.byref(blob))
    if hr != 0:
        raise OSError(f"D3DDisassemble failed: {hr & 0xffffffff:#x}")
    vtbl = ctypes.cast(ctypes.cast(blob, POINTER(c_void_p))[0], POINTER(c_void_p))
    get_ptr = ctypes.WINFUNCTYPE(c_void_p, c_void_p)(vtbl[3])
    get_size = ctypes.WINFUNCTYPE(c_size_t, c_void_p)(vtbl[4])
    release = ctypes.WINFUNCTYPE(c_uint, c_void_p)(vtbl[2])
    text = ctypes.string_at(get_ptr(blob), get_size(blob)).decode("ascii", "replace")
    release(blob)
    return text


if __name__ == "__main__":
    text = disassemble(open(sys.argv[1], "rb").read())
    if len(sys.argv) > 2:
        open(sys.argv[2], "w").write(text)
    else:
        print(text)
