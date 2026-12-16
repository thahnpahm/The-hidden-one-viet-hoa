# The Hidden One - Việt hóa

Công cụ Việt hóa cho game **The Hidden One (异人之下)** trên PC: đọc chữ tiếng Trung trên màn hình
và hiện bản dịch tiếng Việt **đè lên đúng chỗ chữ gốc**, theo thời gian thực.

App **không sửa file game, không can thiệp tiến trình game**. Nó chỉ chụp vùng màn hình bạn chọn,
nhận dạng chữ (OCR), dịch, rồi hiện kết quả. Vì vậy không đụng tới hệ thống chống gian lận của game,
và vẫn chạy được sau mỗi lần game cập nhật.

## Tính năng

- **Tự động dịch toàn màn hình ngay khi mở app + phím `F7` chống lag combat**: mặc định quét toàn bộ màn hình chứa game mà không cần kéo chuột chọn vùng. Khi vào đánh boss/PvP, nhấn **`F7`** để tắt nhanh chế độ toàn màn hình (chuyển về vùng phụ đề đã chọn hoặc tạm nghỉ cho nhẹ máy), nhấn lại **`F7`** để bật toàn màn hình xem menu/chiêu thức. Hỗ trợ thêm chế độ **Theo cửa sổ game đang mở** trong menu khay hệ thống.
- **Chụp màn hình WGC / DXGI & Tone-mapping HDR (an toàn ACE)**: tự động ưu tiên **Windows Graphics Capture (WGC)** theo cửa sổ game (bỏ qua overlay tự nhiên, **tắt `WDA_EXCLUDEFROMCAPTURE`** để giảm rủi ro bị Tencent ACE gắn cờ), dự phòng **DXGI Desktop Duplication** (`GetFrameDirtyRects` + `CopySubresourceRegion`) và **GDI BitBlt**; hỗ trợ tự nhận **Windows HDR** (`FP16 -> sRGB`) chống cháy trắng chữ phụ đề.
- **Kết xuất DirectComposition (`WS_EX_NOREDIRECTIONBITMAP`) & Thanh phụ đề rời**: mặc định vẽ qua DXGI Flip SwapChain (không tốn CPU/DWM khi chữ đứng yên, giữ nhịp khung hình game DX12) với tùy chọn **Thanh phụ đề rời (`DetachedBar`)** cực gọn ở đáy màn hình để đánh PvP rank yên tâm hơn với ACE.
- **Lưới ô thông minh 16×9 & OCR theo lô không chặn mạng**: chia màn hình thành lưới ô chống rung TAA/dither, chỉ nhận dạng vùng chữ đổi mới (ưu tiên giữ phụ đề đáy màn hình), gom **nhận dạng theo lô `rec.onnx`** với bộ nhớ `.opt.onnx` khởi động nhanh; tách riêng **luồng OCR** và **luồng dịch** để câu đã có thuật ngữ/cache hiện ra tức thì ở **0 ms**.
- **Giao diện overlay phẳng, màu đục rõ nét, chuẩn tiếng Việt**: thẻ màu đục phẳng (không gradient, không đổ bóng mờ), viền sắc nét và **nhúng sẵn phông chữ `Be Vietnam Pro`** tối ưu dấu tiếng Việt (hỗ trợ đặt thêm `font.ttf` tùy ý cạnh `DichGame.exe`).
- **Tùy chỉnh trực tiếp qua Khay hệ thống (System Tray)**: chuột phải biểu tượng ở góc dưới phải màn hình để đổi chế độ quét, chế độ hiển thị (*Đè tại chỗ* / *Thanh phụ đề rời*), nguồn chụp (*Tự động* / *WGC* / *DXGI* / *BitBlt*), giao diện, độ mờ (100% đục / 90% / 78%), phông chữ, cỡ chữ, nguồn dịch (**Google / MyMemory / LLM API**), mở `thuat_ngu.txt`, `cau_hinh.ini` hoặc xóa cache.
- **Thuật ngữ Aho-Corasick `O(N)` & Tùy chọn LLM kiếm hiệp (`Gemini` / `DeepSeek` / `Ollama`)**: dùng bộ khớp `LeftmostLongest` khớp chính xác cụm dài trước cụm ngắn (vd `异人之下` trước `异人`), hỗ trợ trỏ tới bất kỳ endpoint tương thích OpenAI nào trong `cau_hinh.ini` để dịch mượt văn phong Hán–Việt (có gửi kèm thuật ngữ khớp trong câu).

## Tải về và cài đặt

Vào mục [**Releases**](https://github.com/thahnpahm/The-hidden-one-viet-hoa/releases/latest), chọn một trong hai:

- **Bộ cài (khuyên dùng)**: `TheHiddenOne-VietHoa-Setup-v….exe`. Chạy file, bấm Next tới hết. Không cần quyền admin. Cài đè bản mới vẫn giữ bảng thuật ngữ bạn đã sửa.
- **Bản giải nén**: `TheHiddenOne-VietHoa-v….zip`. Giải nén ra thư mục bất kỳ (**không** đặt vào thư mục game) rồi chạy `DichGame.exe`.

Yêu cầu: Windows 10 (bản 2004 trở lên) hoặc Windows 11, 64-bit, có mạng để dịch các câu chưa có trong cache/thuật ngữ.

## Build từ mã nguồn

Cần thêm Python 3 (chỉ để chạy script tải model một lần) và Rust (`cargo`).

```powershell
git clone https://github.com/thahnpahm/The-hidden-one-viet-hoa.git
cd The-hidden-one-viet-hoa

# Tải model OCR (models\) và onnxruntime.dll vào thư mục này, chỉ cần chạy 1 lần
powershell -ExecutionPolicy Bypass -File chuan_bi.ps1

# Build (nếu thư mục chứa ký tự tiếng Việt có dấu trên MinGW GNU, đặt CARGO_TARGET_DIR sang thư mục không dấu)
cd rust
cargo build --release
copy target\release\dichgame.exe ..\DichGame.exe
```

Đóng gói bản phát hành (cần thêm [Inno Setup 6](https://jrsoftware.org/isinfo.php)):

```powershell
powershell -ExecutionPolicy Bypass -File dong_goi.ps1 1.3.0
```

## Sử dụng

1. Trong game, chọn chế độ hiển thị **Windowed** hoặc **Borderless**. Ở chế độ Fullscreen thật, game sẽ che khung dịch.
2. Chạy `DichGame.exe`: mặc định app **tự động dịch toàn màn hình** luôn.
3. Khi cần nhẹ máy tối đa lúc combat, nhấn **F7** để tắt nhanh toàn màn hình (hoặc nhấn **F8** khoanh riêng ô phụ đề).

| Phím | Tác dụng |
|---|---|
| **F7** | Bật / tắt nhanh dịch toàn màn hình (tránh lag combat) |
| **F8** | Chọn vùng chữ riêng (vd chỉ khung phụ đề) |
| **F9** | Tạm dừng / tiếp tục (tạm dừng thì bản dịch ẩn đi, thấy lại chữ gốc) |
| **F10** | Thoát |

Hướng dẫn ngắn dạng văn bản: [HUONG_DAN.txt](HUONG_DAN.txt).

## Cấu trúc mã nguồn

| Đường dẫn | Nội dung |
|---|---|
| `rust/src/main.rs` | Điểm vào, 2 luồng tách biệt (`ocr_worker` + `translate_worker`), kéo vùng chọn |
| `rust/src/capture.rs` | Chụp WGC (`HWND`/Monitor), DXGI (`DirtyRects` + ROI), HDR FP16 tone-map, `BitBlt` |
| `rust/src/config.rs` | Lưu/nạp `cau_hinh.ini` (chế độ quét, nguồn chụp, hiển thị rời, LLM BYOK) |
| `rust/src/glossary.rs` | Aho-Corasick `LeftmostLongest` $O(N)$, bảo vệ mã `ZXnX`, hậu xử lý tiếng Việt |
| `rust/src/translate.rs` | Cache `cache.tsv`, bộ dịch Google/MyMemory có backoff + LLM API tương thích OpenAI |
| `rust/src/ocr.rs` | Lưới ô 16×9, box-filter + LUT, PaddleOCR PP-OCRv5 theo lô & `.opt.onnx` cache |
| `rust/src/render.rs` | DirectComposition SwapChain + DIB cache, `FontCache`, thẻ màu đục phẳng, `DetachedBar` |
| `rust/src/tray.rs` | Biểu tượng & menu chuột phải ở khay hệ thống |
| `rust/assets/` | Font `BeVietnamPro-SemiBold.ttf` (giấy phép OFL trong `licenses/`) |
| `thuat_ngu.txt` | Bảng thuật ngữ nhân vật, chiêu thức và giao diện *The Hidden One* |

## Phát triển & Kiểm thử

```powershell
cd rust
cargo test --release
cargo test --release live_translate_smoke -- --ignored --nocapture
cargo test --release render_visual_preview -- --ignored --nocapture
```
