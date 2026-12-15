# The Hidden One - Việt hóa

Overlay dịch màn hình cho game **The Hidden One (异人之下)**, Trung → Việt, trên Windows, viết bằng Rust (`DichGame.exe`).
Không đụng vào file hay tiến trình game: chỉ chụp vùng màn hình, OCR, dịch và hiện khung nổi.

- **OCR**: PaddleOCR PP-OCRv5 (ONNX, chạy offline trên CPU), khoảng 30–200 ms mỗi lần đọc.
  Từ điển 18k chữ nên đọc được chữ hiếm như 炁, 醮, 箓 mà Windows OCR bỏ sót.
- **Dịch**: Google Translate, có cache ra `cache.tsv` nên câu đã gặp hiện tức thì.
- **Thuật ngữ**: `thuat_ngu.txt` (`中文=Tiếng Việt`), sửa khi đang chơi là có hiệu lực ngay.
  Thuật ngữ được thay bằng mã giữ chỗ (`ZXA`, `ZXB`…) trước khi gửi đi, nên Google không làm sai tên riêng.
- Chỉ OCR khi ảnh vùng chữ đổi; câu OCR lệch dưới 10% coi như cùng câu, khung không nháy.
- Khung dịch được ẩn khỏi ảnh chụp màn hình (`WDA_EXCLUDEFROMCAPTURE`), nên app không đọc lại chính nó.

## Build

```powershell
powershell -ExecutionPolicy Bypass -File chuan_bi.ps1   # tải models\ + onnxruntime.dll (cần Python)
cd rust
cargo build --release
copy target\release\dichgame.exe ..\DichGame.exe
```

Test: `cargo test` (logic). `cargo test -- --ignored --nocapture` chạy trọn vòng OCR + dịch
trên ảnh mẫu `sub0..2.bgra` (800×90) trong thư mục `DICH_TEST_DIR`.

## Dùng

Xem [HUONG_DAN.txt](HUONG_DAN.txt). Tóm tắt: chạy `chuan_bi.ps1` một lần, chạy `DichGame.exe`,
**F8** chọn vùng phụ đề, **F9** tạm dừng, **F10** thoát.
