"""Print a DXBC shader's output signature, bound resources and cbuffer layout.

usage: python -I dxbc_info.py [--vars] <shader> ...
"""
import struct
import sys

BIND_TYPES = {0: "cbuffer", 1: "tbuffer", 2: "texture", 3: "sampler", 4: "uav", 5: "structured",
              6: "rwstructured", 7: "byteaddr", 8: "rwbyteaddr", 9: "append", 10: "consume", 11: "rwstructured+ctr"}
DIMS = {0: "", 1: "buffer", 2: "1d", 3: "1darray", 4: "2d", 5: "2darray", 6: "2dms", 7: "2dmsarray",
        8: "3d", 9: "cube", 10: "cubearray", 11: "bufferex"}
COMP = {0: "?", 1: "uint", 2: "int", 3: "float"}


def cstr(buf, at):
    end = buf.index(b"\0", at)
    return buf[at:end].decode("ascii", "replace")


def chunks(d):
    assert d[:4] == b"DXBC", "not DXBC"
    n = struct.unpack_from("<I", d, 28)[0]
    for i in range(n):
        off = struct.unpack_from("<I", d, 32 + 4 * i)[0]
        fourcc, size = d[off:off + 4], struct.unpack_from("<I", d, off + 4)[0]
        yield fourcc.decode("ascii", "replace"), d[off + 8:off + 8 + size]


def signature(c, kind):
    count = struct.unpack_from("<I", c, 0)[0]
    stride, base = {"OSGN": (24, 0), "ISGN": (24, 0), "OSG5": (28, 4), "OSG1": (32, 4), "ISG1": (32, 4)}[kind]
    out = []
    for i in range(count):
        e = 8 + i * stride + base
        name_off, idx, sysval, comp, reg = struct.unpack_from("<5I", c, e)
        mask = c[e + 20]
        m = "".join(ch for b, ch in zip(range(4), "xyzw") if mask >> b & 1)
        out.append(f"{cstr(c, name_off)}{idx} r{reg}.{m} {COMP.get(comp, comp)}")
    return out


def rdef(c, want_vars):
    cb_count, cb_off, bind_count, bind_off = struct.unpack_from("<4I", c, 0)
    minor, major, prog = c[16], c[17], struct.unpack_from("<H", c, 18)[0]
    lines = []
    for i in range(bind_count):
        e = bind_off + i * 32
        name_off, ty, ret, dim, samples, point, cnt, flags = struct.unpack_from("<8I", c, e)
        lines.append(f"  {BIND_TYPES.get(ty, ty):<10} {DIMS.get(dim, dim):<9} slot {point:<2} {cstr(c, name_off)}")
    if want_vars:
        var_stride = 40 if major >= 5 else 24
        for i in range(cb_count):
            e = cb_off + i * 24
            name_off, var_count, var_off, size = struct.unpack_from("<4I", c, e)
            names = []
            for v in range(var_count):
                ve = var_off + v * var_stride
                vname, start, vsize = struct.unpack_from("<3I", c, ve)
                names.append(f"{cstr(c, vname)}@{start}")
            lines.append(f"  cbuffer {cstr(c, name_off)} ({size} B): {', '.join(names)}")
    return f"sm{major}.{minor}", lines


def main():
    args = sys.argv[1:]
    want_vars = "--vars" in args
    for path in (a for a in args if a != "--vars"):
        d = open(path, "rb").read()
        name = path.replace("\\", "/").rsplit("/", 1)[-1]
        info = {k: v for k, v in chunks(d)}
        model, res = rdef(info["RDEF"], want_vars) if "RDEF" in info else ("?", [])
        outs = next((signature(info[k], k) for k in ("OSG1", "OSG5", "OSGN") if k in info), [])
        print(f"== {name} [{model}]")
        print(f"  outputs: {', '.join(outs) if outs else '(none)'}")
        for line in res:
            print(line)


if __name__ == "__main__":
    main()
