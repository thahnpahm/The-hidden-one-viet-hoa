# DichGame

Overlay dịch màn hình game Trung → Việt cho Windows, viết bằng Rust.
Không đụng vào file hay tiến trình game: chỉ chụp vùng màn hình, OCR, dịch và hiện khung nổi.

- **OCR**: Windows OCR (`zh-Hans`), khoảng 5–30 ms mỗi lần đọc.
- **Dịch**: Google Translate, có cache ra `cache.tsv` nên câu đã gặp hiện tức thì.
- **Thuật ngữ**: `thuat_ngu.txt` (`中文=Tiếng Việt`), sửa khi đang chơi là có hiệu lực ngay.
  Thuật ngữ được thay bằng mã giữ chỗ (`ZXA`, `ZXB`…) trước khi gửi đi, nên Google không làm sai tên riêng.
- Chỉ OCR khi ảnh vùng chữ đổi; câu OCR lệch dưới 10% coi như cùng câu, khung không nháy.
- Khung dịch được ẩn khỏi ảnh chụp màn hình (`WDA_EXCLUDEFROMCAPTURE`), nên app không đọc lại chính nó.

## Build

```powershell
cd rust
cargo build --release
copy target\release\dichgame.exe ..\DichGame.exe
```

Test: `cargo test` (logic), `cargo test -- --ignored --nocapture` (chụp màn hình + OCR thật).

## Dùng

Xem [HUONG_DAN.txt](HUONG_DAN.txt). Tóm tắt: cài gói OCR tiếng Trung một lần, chạy `DichGame.exe`,
**F8** chọn vùng phụ đề, **F9** tạm dừng, **F10** thoát.
