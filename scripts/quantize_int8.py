"""Tạo model PP-OCRv5 INT8 QDQ từ thư mục ảnh chụp màn hình game (calibration).

Dùng tùy chọn khi muốn giảm ~65-75% dung lượng `models/` hoặc tăng tốc CPU VNNI:
    pip install onnxruntime pillow numpy
    python scripts/quantize_int8.py --calib-dir path/to/screenshots

Sau khi chạy xong, app tự ưu tiên `models/det_int8.onnx` và `models/rec_int8.onnx` nếu tìm thấy.
"""

import argparse
from pathlib import Path

import numpy as np
from PIL import Image
from onnxruntime.quantization import (
    CalibrationDataReader,
    QuantFormat,
    QuantType,
    quantize_static,
)


class ImageFolderReader(CalibrationDataReader):
    def __init__(self, input_name: str, images: list[Path], target_hw: tuple[int, int], mode: str):
        self.input_name = input_name
        self.images = images
        self.h, self.w = target_hw
        self.mode = mode
        self.idx = 0

    def get_next(self):
        if self.idx >= len(self.images):
            return None
        p = self.images[self.idx]
        self.idx += 1
        img = Image.open(p).convert("RGB").resize((self.w, self.h), Image.Resampling.BILINEAR)
        arr = np.asarray(img, dtype=np.float32) / 255.0
        if self.mode == "det":
            mean = np.array([0.485, 0.456, 0.406], dtype=np.float32)
            std = np.array([0.229, 0.224, 0.225], dtype=np.float32)
            arr = (arr - mean) / std
        else:
            arr = (arr - 0.5) * 2.0
        nchw = np.transpose(arr, (2, 0, 1))[None, ...].copy()
        return {self.input_name: nchw}


def main():
    parser = argparse.ArgumentParser(description="Lượng tử hóa tĩnh QDQ INT8 cho det.onnx & rec.onnx")
    parser.add_argument("--models-dir", default="models", help="Thư mục chứa det.onnx & rec.onnx")
    parser.add_argument("--calib-dir", required=True, help="Thư mục chứa 30-100 ảnh chụp UI game (PNG/JPG)")
    args = parser.parse_args()

    models = Path(args.models_dir)
    calib = sorted(
        [p for p in Path(args.calib_dir).rglob("*") if p.suffix.lower() in {".png", ".jpg", ".jpeg", ".bmp"}]
    )[:120]
    if not calib:
        raise SystemExit(f"Không tìm thấy ảnh calibration trong: {args.calib_dir}")

    import onnxruntime as ort

    det_in = models / "det.onnx"
    det_out = models / "det_int8.onnx"
    det_inp_name = ort.InferenceSession(str(det_in), providers=["CPUExecutionProvider"]).get_inputs()[0].name
    print(f"Đang lượng tử hóa {det_in} -> {det_out} ({len(calib)} ảnh)...")
    quantize_static(
        model_input=str(det_in),
        model_output=str(det_out),
        calibration_data_reader=ImageFolderReader(det_inp_name, calib, (384, 640), "det"),
        quant_format=QuantFormat.QDQ,
        activation_type=QuantType.QUInt8,
        weight_type=QuantType.QInt8,
    )

    rec_in = models / "rec.onnx"
    rec_out = models / "rec_int8.onnx"
    rec_inp_name = ort.InferenceSession(str(rec_in), providers=["CPUExecutionProvider"]).get_inputs()[0].name
    print(f"Đang lượng tử hóa {rec_in} -> {rec_out} ({len(calib)} ảnh)...")
    quantize_static(
        model_input=str(rec_in),
        model_output=str(rec_out),
        calibration_data_reader=ImageFolderReader(rec_inp_name, calib, (48, 320), "rec"),
        quant_format=QuantFormat.QDQ,
        activation_type=QuantType.QUInt8,
        weight_type=QuantType.QInt8,
    )
    print("Hoàn tất! DichGame.exe sẽ tự dùng *_int8.onnx ở lần khởi động tiếp theo.")


if __name__ == "__main__":
    main()
