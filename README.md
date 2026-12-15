# The Hidden One - Việt hóa

Công cụ Việt hóa cho game **The Hidden One (异人之下)** trên PC: đọc chữ tiếng Trung trên màn hình
và hiện bản dịch tiếng Việt trong một khung nổi ngay trên game, theo thời gian thực.

App **không sửa file game, không can thiệp tiến trình game**. Nó chỉ chụp vùng màn hình bạn chọn,
nhận dạng chữ (OCR), dịch, rồi hiện kết quả. Vì vậy không đụng tới hệ thống chống gian lận của game,
và vẫn chạy được sau mỗi lần game cập nhật.

## Tính năng

- **OCR chữ Trung chính xác**: PaddleOCR PP-OCRv5 chạy offline trên CPU. Từ điển 18.000 chữ,
  đọc được cả chữ hiếm hay gặp trong game như 炁, 醮, 箓.
- **Bảng thuật ngữ riêng** (`thuat_ngu.txt`): tên nhân vật, chiêu thức, môn phái được dịch thống nhất,
  ví dụ 张楚岚 → Trương Sở Lam, 罗天大醮 → La Thiên Đại Tiếu. Sửa file khi đang chơi là có hiệu lực ngay.
- **Nhanh**: chỉ OCR khi chữ trên màn hình thay đổi. Câu đã dịch được lưu lại, lần sau hiện tức thì.
- **Không nháy**: OCR lệch vài ký tự giữa các lần quét vẫn được coi là cùng một câu.
- **Gọn**: gói tải về khoảng 26 MB, không cần cài đặt. App dùng khoảng 170 MB RAM khi đã nạp model OCR.

## Tải về (khuyên dùng)

1. Vào mục [**Releases**](https://github.com/thahnpahm/The-hidden-one-viet-hoa/releases/latest) và tải file
   `TheHiddenOne-VietHoa-v….zip`.
2. Giải nén ra một thư mục bất kỳ (**không** đặt vào thư mục game).
3. Chạy `DichGame.exe`. Gói đã có sẵn model OCR và `onnxruntime.dll`, không cần cài thêm gì.

Yêu cầu: Windows 10 (bản 2004 trở lên) hoặc Windows 11, 64-bit, có mạng để dịch.

## Build từ mã nguồn

Cần thêm Python 3 (chỉ để chạy script tải model một lần) và Rust (`cargo`).

```powershell
git clone https://github.com/thahnpahm/The-hidden-one-viet-hoa.git
cd The-hidden-one-viet-hoa

# Tải model OCR (models\) và onnxruntime.dll vào thư mục này, chỉ cần chạy 1 lần
powershell -ExecutionPolicy Bypass -File chuan_bi.ps1

# Build
cd rust
cargo build --release
copy target\release\dichgame.exe ..\DichGame.exe
```

Sau khi xong, thư mục cần có: `DichGame.exe`, `onnxruntime.dll`, `models\` (`det.onnx`, `rec.onnx`, `dict.txt`)
và `thuat_ngu.txt`.

## Sử dụng

1. Trong game, chọn chế độ hiển thị **Windowed** hoặc **Borderless**. Ở chế độ Fullscreen, game sẽ che khung dịch.
2. Chạy `DichGame.exe`. Khung đen ghi "F8: chọn vùng chữ…" hiện ở dưới màn hình.
3. Nhấn **F8**, rồi kéo chuột quanh dòng phụ đề. Nhấn Esc hoặc chuột phải để hủy.
4. Bản dịch hiện ngay phía trên vùng vừa chọn và tự cập nhật khi sang câu mới.

| Phím / chuột | Tác dụng |
|---|---|
| **F8** | Chọn (lại) vùng chữ cần dịch |
| **F9** | Tạm dừng / tiếp tục |
| **F10** | Thoát |
| Kéo chuột trái trên khung dịch | Dời khung đi chỗ khác |
| Chuột phải trên khung dịch | Trả khung về chỗ cũ |

Hướng dẫn ngắn dạng văn bản: [HUONG_DAN.txt](HUONG_DAN.txt).

## Bảng thuật ngữ

`thuat_ngu.txt` có sẵn tên nhân vật và thuật ngữ chính của 异人之下. Mỗi dòng có dạng:

```
张楚岚=Trương Sở Lam
金光咒=Kim Quang Chú
# dòng bắt đầu bằng # là ghi chú
```

- Cụm dài được khớp trước, nên `张楚岚` được ưu tiên hơn `张楚`.
- Khi gửi đi dịch, thuật ngữ được thay bằng mã giữ chỗ (`ZXA`, `ZXB`…), rồi đổi lại thành tên tiếng Việt
  sau khi dịch. Nhờ vậy Google không làm sai tên riêng.
- **Chỉ nên thêm tên riêng và tên chiêu thức.** Với từ thường mà Google đã dịch đúng (ví dụ 炁 → khí),
  đừng thêm vào. Từ bị thay bằng mã thì Google không hiểu nghĩa của nó, nên dịch phần còn lại của câu kém đi.

## Mẹo và xử lý lỗi

- **Chọn vùng vừa khít phụ đề**: OCR nhanh hơn và ít đọc nhầm chữ trên nền game.
- **Khung dịch đặt đè lên phụ đề cũng được**: khung được ẩn khỏi ảnh chụp màn hình, nên app không tự đọc lại nó.
- **Nhấn F8 không có tác dụng**: nếu game chạy bằng quyền admin, hãy chạy `DichGame.exe` bằng *Run as administrator*.
- **Khung báo `[lỗi dịch…]`**: mất mạng, hoặc Google tạm chặn vì gửi quá nhiều yêu cầu. Đợi một lúc là được.
- **Khung báo thiếu `onnxruntime.dll` / `models`**: giải nén lại đủ cả gói zip (giữ nguyên thư mục `models\`
  cạnh `DichGame.exe`). Nếu build từ mã nguồn thì chạy lại `chuan_bi.ps1`.
- **Muốn dịch lại từ đầu**: xóa `cache.tsv`.

## Cách hoạt động

```
Chụp vùng (BitBlt, mỗi 120 ms)
  → ảnh không đổi? bỏ qua
  → OCR PP-OCRv5 (ONNX Runtime) → gom chữ theo hàng
  → câu gần giống câu trước? bỏ qua
  → thay thuật ngữ bằng mã giữ chỗ → cache / Google Translate → trả lại thuật ngữ
  → vẽ khung dịch (Win32, ẩn khỏi ảnh chụp màn hình)
```

| Đường dẫn | Nội dung |
|---|---|
| `rust/src/main.rs` | Toàn bộ mã nguồn: khung dịch, chọn vùng, chụp, OCR, dịch, thuật ngữ, cache |
| `thuat_ngu.txt` | Bảng thuật ngữ |
| `chuan_bi.ps1` | Tải model PP-OCRv5 và `onnxruntime.dll` |
| `HUONG_DAN.txt` | Hướng dẫn sử dụng ngắn |

## Phát triển

```powershell
cd rust
cargo test                              # test logic: thuật ngữ, mã giữ chỗ, khử nhiễu OCR
cargo test -- --ignored --nocapture     # chạy trọn vòng OCR + dịch
```

Test trọn vòng đọc ảnh mẫu `sub0.bgra`…`sub2.bgra` (BGRA thô, 800×90) trong thư mục ghi ở biến môi trường
`DICH_TEST_DIR`. Nó cần `models\` và `onnxruntime.dll` ở thư mục gốc repo.

Toolchain Rust trên Windows có thể là GNU hoặc MSVC. App nạp `onnxruntime.dll` lúc chạy (`ort` với tính năng
`load-dynamic`), nên không cần binary ONNX Runtime riêng cho MSVC.

## Lưu ý

- Bản dịch là **dịch máy**. Câu dài hoặc nhiều thành ngữ có thể chưa tự nhiên.
- App dùng endpoint dịch miễn phí, không chính thức của Google. Chỉ đoạn chữ Trung đã nhận dạng được gửi đi,
  ảnh màn hình không bao giờ rời khỏi máy.
- Đây là dự án cá nhân của người hâm mộ, không liên quan tới nhà phát hành game.

## Ghi công

- [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR): model PP-OCRv5.
- [RapidOCR](https://github.com/RapidAI/RapidOCR): bản ONNX của model.
- [paddleocr_rs_onnx](https://github.com/Craun718/PaddleOCR-rs) và [ort](https://github.com/pykeio/ort): chạy OCR trong Rust.
- Tham khảo cách làm từ [Translumo](https://github.com/ramjke/Translumo), [SubLens](https://github.com/bnsware/SubLens),
  [Interpreter](https://github.com/bquenin/interpreter) và [LunaTranslator](https://github.com/HIllya51/LunaTranslator).
