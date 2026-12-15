# Build bản phát hành: dist\TheHiddenOne-VietHoa-Setup-v<ver>.exe (bộ cài) và dist\TheHiddenOne-VietHoa-v<ver>.zip (bản giải nén chạy luôn).
# Cần: Rust, Inno Setup 6, và models\ + onnxruntime.dll (chạy chuan_bi.ps1 trước).
# Dùng: powershell -ExecutionPolicy Bypass -File dong_goi.ps1 1.2.0
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

$iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
          "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Không thấy Inno Setup 6 (ISCC.exe).' }

# MinGW ld.exe trên Windows gặp lỗi nếu đường dẫn target chứa ký tự có dấu tiếng Việt -> chuyển sang TEMP nếu cần.
$targetDir = "$root\rust\target"
if ($root -match '[^\x00-\x7F]') {
    $targetDir = Join-Path $env:TEMP "dichgame-target"
    $env:CARGO_TARGET_DIR = $targetDir
}

cargo build --release --manifest-path "$root\rust\Cargo.toml"
if ($LASTEXITCODE) { throw 'cargo build lỗi' }

$dist = "$root\dist"; $app = "$dist\app"
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Force "$app\models", "$app\licenses" | Out-Null
Copy-Item "$targetDir\release\dichgame.exe" "$app\DichGame.exe"
Copy-Item "$root\onnxruntime.dll", "$root\thuat_ngu.txt", "$root\HUONG_DAN.txt" $app
Copy-Item "$root\models\det.onnx", "$root\models\rec.onnx", "$root\models\dict.txt" "$app\models"
Copy-Item "$root\licenses\*" "$app\licenses"

& $iscc /Q "/DAppVer=$Version" "$root\installer.iss"
if ($LASTEXITCODE) { throw 'ISCC lỗi' }

$name = "TheHiddenOne-VietHoa-v$Version"
Copy-Item $app "$dist\$name" -Recurse
Compress-Archive -Path "$dist\$name" -DestinationPath "$dist\$name.zip" -CompressionLevel Optimal
Remove-Item "$dist\$name" -Recurse

Get-ChildItem $dist -File | Select-Object Name, @{n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }
