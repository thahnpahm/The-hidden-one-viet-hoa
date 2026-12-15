# Tải model PP-OCRv5 + onnxruntime.dll vào thư mục app (cần Python + mạng, chạy 1 lần).
# Dùng: powershell -ExecutionPolicy Bypass -File chuan_bi.ps1 [thư_mục_app]
param([string]$App = $PSScriptRoot)
$ErrorActionPreference = 'Stop'

python -m pip install --quiet "rapidocr>=3" "onnxruntime==1.31.*"

# RapidOCR tự tải model v5 lần đầu khởi tạo; in ra thư mục model và thư mục onnxruntime.
# (ghi ra file: PowerShell 5.1 làm rơi dấu " khi truyền code qua python -c)
$py = Join-Path $env:TEMP "dichgame_fetch.py"
@'
import os, onnxruntime, rapidocr
from rapidocr import RapidOCR, OCRVersion, ModelType
RapidOCR(params={"Det.ocr_version": OCRVersion.PPOCRV5, "Rec.ocr_version": OCRVersion.PPOCRV5,
                 "Det.model_type": ModelType.MOBILE, "Rec.model_type": ModelType.MOBILE, "Global.use_cls": False})
print(os.path.join(os.path.dirname(rapidocr.__file__), "models"))
print(os.path.join(os.path.dirname(onnxruntime.__file__), "capi"))
'@ | Set-Content -Encoding utf8 $py
$paths = python -I $py 2>$null | Select-Object -Last 2
Remove-Item $py

New-Item -ItemType Directory -Force "$App\models" | Out-Null
Copy-Item "$($paths[0])\ch_PP-OCRv5_det_mobile.onnx" "$App\models\det.onnx"
Copy-Item "$($paths[0])\ch_PP-OCRv5_rec_mobile.onnx" "$App\models\rec.onnx"
Copy-Item "$($paths[1])\onnxruntime.dll" $App
curl.exe -sSfL -o "$App\models\dict.txt" https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/dict/ppocrv5_dict.txt

Get-ChildItem "$App\onnxruntime.dll", "$App\models\*" | Select-Object Name, Length
Write-Host "Xong. Chạy DichGame.exe."
