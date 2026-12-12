#!/usr/bin/env python3
"""Convert the UltraFace RFB-320 ONNX face detector into `ultraface-rfb.bgfd`.

Source model: version-RFB-320.onnx from
https://github.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB (MIT licence, see
ULTRAFACE-LICENSE), commit dffdddda9794a50607cba8f318507a28c1c27cab,
models/onnx/version-RFB-320.onnx, sha256
34cd7e60aeff28744c657de7a3dc64e872d506741de66987f3426f2b79f88017.

The ONNX graph's convolutions, batch normalisations, ReLUs, additions and concatenations become a
flat list of operations with each batch normalisation folded into the convolution before it. The
head reshapes, softmax and box decoding are left out: `filmcraft-faces` does them itself, for any
input size. Weights are stored as IEEE half floats.

Usage: python3 -I convert.py version-RFB-320.onnx ultraface-rfb.bgfd
Needs the `onnx` and `numpy` packages (pip install onnx numpy).

File layout, little-endian:
  b"BGFD0001", u32 op count, then each op:
    1 conv:   u32 in, out, cin, cout, k, stride, pad, dilation, groups, relu;
              f16 weights [cout][cin/groups][k][k], f16 bias [cout]
    2 add:    u32 a, b, out, relu
    3 concat: u32 n, n inputs, out
    4 output: u32 tensor, head (0 = scores, 1 = boxes), level (0..3)
  Tensor 0 is the normalised input picture (3 x H x W).
"""
import sys

import numpy as np
import onnx
from onnx import numpy_helper

def main(src, dst):
    m = onnx.load(src)
    g = m.graph
    init = {t.name: numpy_helper.to_array(t) for t in g.initializer}
    ids = {g.input[0].name: 0}
    nodes = list(g.node)
    consumers = {}
    for n in nodes:
        for i in n.input:
            consumers.setdefault(i, []).append(n)

    def tid(name):
        if name not in ids:
            ids[name] = len(ids)
        return ids[name]

    alias = {}  # output name of a folded node -> the conv output it continues

    def src_name(name):
        while name in alias:
            name = alias[name]
        return name

    ops = []
    conv_of = {}  # tensor name -> op index (for folding)
    heads = []
    for n in nodes:
        a = {x.name: onnx.helper.get_attribute_value(x) for x in n.attribute}
        if n.op_type == "Conv":
            w = init[n.input[1]].astype(np.float64)
            b = init[n.input[2]].astype(np.float64) if len(n.input) > 2 else np.zeros(w.shape[0])
            k = a["kernel_shape"]
            assert k[0] == k[1] and len(set(a["pads"])) == 1 and len(set(a["strides"])) == 1
            dil = a.get("dilations", [1, 1])
            assert dil[0] == dil[1]
            op = {"t": "conv", "in": src_name(n.input[0]), "out": n.output[0], "w": w, "b": b, "k": k[0],
                  "stride": a["strides"][0], "pad": a["pads"][0], "dil": dil[0], "groups": a.get("group", 1), "relu": 0}
            conv_of[n.output[0]] = len(ops)
            ops.append(op)
        elif n.op_type == "BatchNormalization":
            i = conv_of[src_name(n.input[0])]
            op = ops[i]
            gamma, beta, mean, var = (init[x].astype(np.float64) for x in n.input[1:5])
            eps = a.get("epsilon", 1e-5)
            s = gamma / np.sqrt(var + eps)
            op["w"] = op["w"] * s[:, None, None, None]
            op["b"] = (op["b"] - mean) * s + beta
            alias[n.output[0]] = src_name(n.input[0])
        elif n.op_type == "Relu":
            name = src_name(n.input[0])
            op = ops[conv_of[name]] if name in conv_of else [o for o in ops if o.get("out") == name][0]
            assert len(consumers.get(name, [])) <= 1, "a ReLU input used elsewhere can't be folded"
            op["relu"] = 1
            alias[n.output[0]] = name
        elif n.op_type == "Add" and all(src_name(x) in conv_of for x in n.input):
            op = {"t": "add", "a": src_name(n.input[0]), "b": src_name(n.input[1]), "out": n.output[0], "relu": 0}
            conv_of[n.output[0]] = len(ops)
            ops.append(op)
        elif n.op_type == "Concat" and a["axis"] == 1 and all(src_name(x) in conv_of for x in n.input):
            ops.append({"t": "concat", "ins": [src_name(x) for x in n.input], "out": n.output[0]})
            conv_of[n.output[0]] = len(ops) - 1
        elif n.op_type == "Transpose":
            heads.append(src_name(n.input[0]))
        # everything else is head reshaping and box decoding, done in Rust
    # heads come in graph order: scores0, boxes0, scores1, boxes1, ...
    assert len(heads) == 8
    for i, h in enumerate(heads):
        ops.append({"t": "output", "tensor": h, "head": i % 2, "level": i // 2})

    out = bytearray(b"BGFD0001")
    out += np.uint32(len(ops)).tobytes()
    u32 = lambda *v: np.array(v, dtype="<u4").tobytes()
    f16 = lambda x: np.asarray(x, dtype="<f2").tobytes()
    for op in ops:
        if op["t"] == "conv":
            w = op["w"]
            out += u32(1, tid(op["in"]), tid(op["out"]), w.shape[1] * op["groups"], w.shape[0], op["k"], op["stride"], op["pad"],
                       op["dil"], op["groups"], op["relu"])
            out += f16(w.ravel()) + f16(op["b"])
        elif op["t"] == "add":
            out += u32(2, tid(op["a"]), tid(op["b"]), tid(op["out"]), op["relu"])
        elif op["t"] == "concat":
            out += u32(3, len(op["ins"]), *[tid(x) for x in op["ins"]], tid(op["out"]))
        else:
            out += u32(4, tid(op["tensor"]), op["head"], op["level"])
    with open(dst, "wb") as f:
        f.write(out)
    print(f"{len(ops)} ops, {len(out)} bytes")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
