# Face detection model

`ultraface-rfb.bgfd` is UltraFace RFB-320, the "Ultra-Light-Fast-Generic-Face-Detector-1MB" by
Linzaer (MIT licence, [ULTRAFACE-LICENSE](ULTRAFACE-LICENSE)), converted for `filmcraft-faces`.

- Source: https://github.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB, commit
  `dffdddda9794a50607cba8f318507a28c1c27cab`, file `models/onnx/version-RFB-320.onnx`
  (sha256 `34cd7e60aeff28744c657de7a3dc64e872d506741de66987f3426f2b79f88017`).
- Converted with [`convert.py`](convert.py): batch normalisation folded into the convolutions,
  ReLUs and additions folded in, weights stored as half floats, the head reshapes and box decoding
  left to the Rust code. `python3 -I convert.py version-RFB-320.onnx ultraface-rfb.bgfd`
  reproduces the file byte for byte.
- Checked on 2026-12-12: the Rust detector's scores and boxes match ONNX Runtime running the
  original file to within 0.005 (score) and 0.002 (box, fraction of the picture) on test frames.

The anchor sizes, strides and box variances in `src/lib.rs` are the model's published prior-box
settings (`min_boxes`, strides 8/16/32/64, centre variance 0.1, size variance 0.2), checked
against the constants inside the ONNX graph.
