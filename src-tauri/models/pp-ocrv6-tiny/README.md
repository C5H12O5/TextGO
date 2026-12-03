# PP-OCRv6 tiny

Text detection and recognition models used by the built-in PaddleOCR engine for screenshot OCR.
They are embedded into the backend binary at compile time.

| File                  | Source                                                                                                                                |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `det.onnx`, `det.yml` | [PaddlePaddle/PP-OCRv6_tiny_det_onnx](https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_det_onnx) (`inference.onnx`, `inference.yml`) |
| `rec.onnx`, `rec.yml` | [PaddlePaddle/PP-OCRv6_tiny_rec_onnx](https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_rec_onnx) (`inference.onnx`, `inference.yml`) |

The recognition config contains the 6,904-character dictionary (simplified/traditional Chinese, Latin
letters, digits and punctuation; no Japanese kana).

Copyright PaddlePaddle Authors. Licensed under the
[Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0).

SHA-256:

```text
193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8  det.onnx
9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6  rec.onnx
```
