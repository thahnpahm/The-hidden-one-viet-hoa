# Tải model PP-OCRv5 + onnxruntime.dll vào thư mục app (cần Python + mạng, chạy 1 lần).
# Dùng: powershell -ExecutionPolicy Bypass -File chuan_bi.ps1 [thư_mục_app]
param([string]$App = $PSScriptRoot)
$ErrorActionPreference = 'Stop'

python -m pip install --quiet "rapidocr>=3" "onnxruntime==1.31.*"
if ($LASTEXITCODE) { throw 'Cài đặt rapidocr / onnxruntime thất bại.' }

# RapidOCR tự tải model v5 lần đầu khởi tạo; in ra thư mục model và thư mục onnxruntime.
$py = Join-Path $env:TEMP "dichgame_fetch_$PID.py"
try {
@'
import os, onnxruntime, rapidocr
from rapidocr import RapidOCR, OCRVersion, ModelType
RapidOCR(params={"Det.ocr_version": OCRVersion.PPOCRV5, "Rec.ocr_version": OCRVersion.PPOCRV5,
                 "Det.model_type": ModelType.MOBILE, "Rec.model_type": ModelType.MOBILE, "Global.use_cls": False})
print(os.path.join(os.path.dirname(rapidocr.__file__), "models"))
print(os.path.join(os.path.dirname(onnxruntime.__file__), "capi"))
'@ | Set-Content -Encoding utf8 $py
    $paths = python -I $py 2>$null | Select-Object -Last 2
    if ($LASTEXITCODE -or $paths.Count -lt 2) { throw 'Không lấy được đường dẫn model RapidOCR.' }
} finally {
    Remove-Item $py -ErrorAction SilentlyContinue
}

$det = Join-Path $paths[0] "ch_PP-OCRv5_det_mobile.onnx"
$rec = Join-Path $paths[0] "ch_PP-OCRv5_rec_mobile.onnx"
$ort = Join-Path $paths[1] "onnxruntime.dll"
foreach ($f in @($det, $rec, $ort)) {
    if (-not (Test-Path $f)) { throw "Thiếu tệp nguồn: $f" }
}

New-Item -ItemType Directory -Force "$App\models" | Out-Null
Copy-Item $det "$App\models\det.onnx" -Force
Copy-Item $rec "$App\models\rec.onnx" -Force
Copy-Item $ort $App -Force
curl.exe -sSfL -o "$App\models\dict.txt" https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/dict/ppocrv5_dict.txt
if ($LASTEXITCODE) { throw 'Tải ppocrv5_dict.txt thất bại.' }

Get-ChildItem "$App\onnxruntime.dll", "$App\models\*" | Select-Object Name, Length
Write-Host "Xong. Chạy DichGame.exe."
