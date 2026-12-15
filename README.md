# The Hidden One - Việt hóa

Công cụ Việt hóa cho game **The Hidden One (异人之下)** trên PC: đọc chữ tiếng Trung trên màn hình
và hiện bản dịch tiếng Việt **đè lên đúng chỗ chữ gốc**, theo thời gian thực.

App **không sửa file game, không can thiệp tiến trình game**. Nó chỉ chụp vùng màn hình bạn chọn,
nhận dạng chữ (OCR), dịch, rồi hiện kết quả. Vì vậy không đụng tới hệ thống chống gian lận của game,
và vẫn chạy được sau mỗi lần game cập nhật.

## Tính năng

- **Tự động dịch toàn màn hình ngay khi mở app + phím `F7` chống lag combat**: mặc định quét toàn bộ màn hình chứa game mà không cần kéo chuột chọn vùng. Khi vào đánh boss/PvP, nhấn **`F7`** để tắt nhanh chế độ toàn màn hình (chuyển về vùng phụ đề đã chọn hoặc tạm nghỉ cho nhẹ máy), nhấn lại **`F7`** để bật toàn màn hình xem menu/chiêu thức. Hỗ trợ thêm chế độ **Theo cửa sổ game đang mở** trong menu khay hệ thống.
- **Giao diện overlay mượt, chuẩn tiếng Việt**: dùng cửa sổ phân lớp 32-bit alpha (`UpdateLayeredWindow`) với thẻ bo góc khử răng cưa, viền mảnh, đổ bóng mềm và **nhúng sẵn phông chữ `Be Vietnam Pro`** tối ưu dấu tiếng Việt (hỗ trợ đặt thêm `font.ttf` tùy ý cạnh `DichGame.exe`).
- **Tùy chỉnh trực tiếp qua Khay hệ thống (System Tray)**: chuột phải biểu tượng ở góc dưới phải màn hình để đổi chế độ quét, giao diện (*Thủy mặc Kim* / *Tối tối giản* / *Đen đặc*), độ mờ (72% / 88% / 97%), phông chữ, cỡ chữ, nguồn dịch, mở bảng thuật ngữ hoặc xóa cache.
- **Tự nhớ cấu hình (`cau_hinh.ini`)**: vùng quét và thiết lập giao diện được lưu lại tự động cho lần mở sau.
- **Dịch đè thông minh & không tràn**: tự co cỡ chữ cho vừa chữ gốc, nút ngắn giữ khung gọn gàng không đè nút bên cạnh, tự kẹp trong màn hình và tránh chồng đè giữa các dòng menu.
- **Bấm xuyên qua**: khung dịch không chặn chuột, bạn vẫn bấm vào game bình thường.
- **OCR chữ Trung chính xác**: PaddleOCR PP-OCRv5 chạy offline trên CPU, nhận dạng cả dòng một lần. Từ điển 18.000 chữ, đọc được cả chữ hiếm hay gặp trong game như 炁, 醮, 箓.
- **Bảng thuật ngữ 2 tầng (`thuat_ngu.txt`)**:
  - `中文==Tiếng Việt`: khớp nguyên cụm UI/menu/chiến đấu tức thì trong 0ms không cần gọi mạng.
  - `中文=Tiếng Việt`: tên nhân vật, chiêu thức, môn phái (tự chèn khoảng trắng bảo vệ mã giữ chỗ và chuẩn hóa dấu câu tiếng Việt). Sửa file khi đang chơi là có hiệu lực ngay.
- **Dịch bền bỉ 3 tầng (hỗ trợ proxy tự động)**: gửi Google Translate `gtx` bằng `POST` (gộp tới 800 ký tự, không lỗi tràn URL với đoạn mô tả dài), tự động chuyển sang Google `clients5` POST và `MyMemory` nếu bị chặn 429/403 hoặc lỗi mạng, đồng thời tự nhận proxy `HTTP_PROXY`/`HTTPS_PROXY` từ biến môi trường.
- **Chống nháy**: chỉ OCR khi chữ trên màn hình thay đổi, lọc nhiễu cân xứng và chống chớp tắt khi hiệu ứng chiêu thức lướt qua 1 khung hình.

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
| `rust/src/main.rs` | Điểm vào, khóa chạy đơn bản, vòng lặp worker, chọn vùng kéo chuột chống nháy |
| `rust/src/config.rs` | Lưu/nạp `cau_hinh.ini` và kiểm tra vùng chọn hợp lệ |
| `rust/src/glossary.rs` | Bảng thuật ngữ 2 tầng (`==` / `=`), bảo vệ mã `ZXnX`, hậu xử lý tiếng Việt |
| `rust/src/translate.rs` | Cache `cache.tsv`, bộ dịch 3 tầng Google POST + `clients5` + MyMemory |
| `rust/src/ocr.rs` | Chụp màn hình `BitBlt`, FNV-1a hash, PaddleOCR PP-OCRv5, gom dòng/cụm |
| `rust/src/render.rs` | Font nhúng `Be Vietnam Pro`, bộ kết xuất 32-bit alpha bo góc SDF + đổ bóng |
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
