# GreenC

**Đặt hạn mức một lần. Giữ ổ C luôn xanh mỗi ngày.**

[English](README.md) | **Tiếng Việt**

- **Trang chủ & Tải về:** https://greenc.cungchat.com
- **Nền tảng:** Windows 10 / 11 (64-bit)
- **Phiên bản:** 2.4.2 (Rust + Tauri v2 + Svelte 5)
- **Ngôn ngữ:** Tiếng Việt & English
- **Giấy phép:** [Apache License 2.0](LICENSE)

---

**GreenC** là ứng dụng dọn dẹp và bảo vệ ổ C gọn nhẹ, chạy 100% cục bộ trên Windows, phát triển bởi [Cùng Chat](https://cungchat.com). Chỉ cần đặt hạn mức tối đa cho ổ đĩa một lần — GreenC sẽ tự động phân tích sâu, dọn sạch file rác, nén lưu vào **Kho an toàn 7 ngày** và bảo vệ ổ C của bạn mỗi ngày.

## Điểm nổi bật

- **Đặt hạn mức một lần:** Thiết lập ngưỡng dung lượng tối đa cho từng ổ đĩa; bộ bảo vệ chạy ngầm (chu kỳ 45 giây) tự động canh giữ ổ C mỗi ngày.
- **Tự động phân tích sâu & dọn nhanh gấp ~4,5 lần:** Phát hiện bộ nhớ đệm từ Zalo PC, Chrome, Edge, Windows Temp; nén sao lưu 11.900 file (1,4 GB) chỉ trong ~100 giây.
- **Kho an toàn 7 ngày (Canary Safety Vault):** Không xóa vĩnh viễn ngay lập tức — file đã dọn được nén gọn thành gói ZIP64 trên ổ D để bạn khôi phục lẻ từng file hoặc cả gói chỉ bằng 1 cú bấm.
- **Di chuyển thư mục sang ổ D an toàn:** Chuyển `Downloads`, `Documents`, `Pictures`, `Videos` và dữ liệu ứng dụng nặng sang ổ D mà không làm hỏng phần mềm, có nút hoàn tác bất cứ lúc nào.
- **Tốn cực ít RAM & cài siêu nhanh:** Bộ cài chỉ 5,6 MB (không cần quyền Admin) và chạy ngầm dưới khay hệ thống tốn **< 15 MB RAM**.
- **Riêng tư tuyệt đối:** Mọi thứ xử lý hoàn toàn trên máy tính của bạn, không tải dữ liệu cá nhân lên mạng.
- **Hỗ trợ 2 ngôn ngữ chính:** **Tiếng Việt** và **English**, chuyển đổi trực tiếp không cần khởi động lại.

---

## Tính năng & Ảnh chụp màn hình thực tế

### 1. Trang chủ — Làm xanh ổ C: ngay & Hiệu quả của GreenC
Xem nhanh tình trạng ổ C so với mục tiêu xanh, bấm 1 chạm để chạy dọn dẹp 5 tầng theo mục tiêu, và theo dõi biểu đồ dung lượng đã giải phóng thực tế cùng nhóm ứng dụng sinh nhiều rác nhất.

![Trang chủ GreenC](docs/screenshots/dashboard.png)

### 2. Khôi phục dữ liệu 1 chạm & Kho an toàn 7 ngày
Xem toàn bộ các gói dự phòng đã dọn và thư mục đã di chuyển gom theo ngày hoặc ứng dụng, xem lẻ từng tệp và khôi phục về đúng chỗ cũ chỉ với 1 cú bấm.

![Khôi phục & Kho an toàn GreenC](docs/screenshots/vault.png)

### 3. Di chuyển dữ liệu sang ổ D an toàn
Chuyển dữ liệu Zalo PC, thư mục cá nhân Windows (`Downloads`, `Documents`, `Pictures`, `Videos`) và dữ liệu ứng dụng nặng sang ổ D hàng loạt hoặc từng mục, có thể hoàn tác bất cứ lúc nào.

![Di chuyển sang ổ D trên GreenC](docs/screenshots/relocate.png)

### 4. Dọn dẹp chi tiết thông minh
Tùy chọn hồ sơ dọn dẹp từ Temp Windows, trình duyệt, ứng dụng chat & mạng xã hội, Crash Dumps, gói Dev và bản cũ — luôn bật sẵn cơ chế bảo vệ Canary Safety Vault.

![Dọn dẹp GreenC](docs/screenshots/cleanup.png)

### 5. Bản đồ ổ đĩa (Space Lens) & Dự báo tăng trưởng
Theo dõi dung lượng trống ổ C, tốc độ phình dung lượng mỗi ngày, dự báo số ngày trước khi đầy và xem bản đồ **Space Lens** để nhận diện ngay thư mục chiếm chỗ nhiều nhất.

![Bản đồ ổ đĩa Space Lens trên GreenC](docs/screenshots/spacelens.png)

### 6. Cài đặt & Hạn mức theo ổ đĩa
Đổi ngôn ngữ tức thì giữa 50 ngôn ngữ, chọn giao diện Sáng/Tối, chọn ổ dự phòng, chỉnh số ngày giữ bản lưu và đặt mục tiêu bảo vệ chạy ngầm cho từng ổ đĩa.

![Cài đặt GreenC](docs/screenshots/settings.png)

---

## Kiến trúc hệ thống

[![Sơ đồ kiến trúc hệ thống GreenC v2](docs/architecture.png)](docs/architecture.html)

> Sơ đồ Archify tương tác: mở trực tiếp file [`docs/architecture.html`](docs/architecture.html) trên trình duyệt để phóng to và xem chi tiết từng thành phần.

### Cấu trúc mã nguồn

| Thư mục | Vai trò |
|---|---|
| `crates/greenc-core` | Kiểu dữ liệu cốt lõi, cấu hình, bộ điều phối `TaskControl` (tạm dừng/tiếp tục/hủy), xử lý lỗi |
| `crates/greenc-win32` | Tầng bọc RAII an toàn cho Windows API (khóa tệp, Restart Manager, NTFS Junction, Known Folders, nén WOF, khóa đơn phiên bản) |
| `crates/greenc-storage` | Cơ sở dữ liệu SQLite WAL nhúng (`rusqlite`), nâng cấp lược đồ, sửa đường dẫn Kho dự phòng |
| `crates/greenc-i18n` | Đa ngôn ngữ **Tiếng Việt** & **English**, chuyển đổi trực tiếp |
| `crates/greenc-scanner` | Bộ quét ổ đĩa đa luồng `rayon`, bản đồ Space Lens, lịch sử tăng trưởng và dự báo đầy ổ đĩa |
| `crates/greenc-vault` | Nén ZIP64 song song, kiểm tra Canary, khôi phục lẻ từng file & tự động hoàn tác |
| `crates/greenc-relocate` | Chuyển dữ liệu đa chiến lược (Known Folders, cấu hình ứng dụng, hướng dẫn, NTFS Junction) & thu gọn tệp |
| `crates/greenc-cli` | Công cụ dòng lệnh chẩn đoán, tự động hóa và xuất/nhập quy tắc JSON |
| `crates/greenc-app` & `ui/` | Ứng dụng Desktop Tauri v2 + Svelte 5 tích hợp `BackgroundGuardian` (45 giây) & chế độ khay hệ thống tiết kiệm RAM |

---

## Tải về

**Cách 1 — Microsoft Store / winget (khuyên dùng, đã ký số bởi Microsoft, không bị SmartScreen cảnh báo):**

Cài trực tiếp từ **[Microsoft Store](https://apps.microsoft.com/detail/9PBP3CX1MRQ0)**, hoặc mở Terminal và chạy:

```powershell
winget install --id 9PBP3CX1MRQ0 --source msstore
```

**Cách 2 — bộ cài đặt rời:** tải `GreenC-Setup-<phiên bản>.exe` (~5,6 MB, cài cho riêng người dùng, không cần quyền Admin) tại **[GitHub Releases](https://github.com/cungchatcom-dotcom/greenC/releases/latest)** (bộ cài macOS & Linux có sẵn tại **[https://greenc.cungchat.com](https://greenc.cungchat.com)**).

> **Gặp màn hình xanh "Windows protected your PC" (SmartScreen)?** Bộ cài `.exe` rời chưa được ký số — việc ký qua SignPath Foundation đang được xét duyệt. SmartScreen cảnh báo với mọi file `.exe` mới chưa ký. Bấm **More info (Thông tin thêm) → Run anyway (Vẫn chạy)**, hoặc cài từ Microsoft Store / `winget` ở trên.
>
> Kiểm tra file tải về đúng là bản chính thức (so với `SHA256SUMS.txt` trong trang Release):
>
> ```powershell
> Get-FileHash .\GreenC-Setup-<phiên bản>.exe -Algorithm SHA256
> ```

---

## Tự build từ mã nguồn

Yêu cầu: Windows 10/11 (64-bit), Rust `1.83+`, Node.js `20+`, pnpm `10+`.

```powershell
pnpm --dir ui install
cargo test --workspace
pnpm --dir ui build
cargo run -p greenc-app
```

---

## Giấy phép sử dụng

GreenC là phần mềm mã nguồn mở phát hành theo giấy phép **[Apache License 2.0](LICENSE)** (`Apache-2.0`).

- **Được phép:** Sử dụng miễn phí cho cả mục đích cá nhân và thương mại, chỉnh sửa, phân phối và đóng góp theo các điều khoản của giấy phép Apache 2.0.

Liên hệ hỗ trợ: **cungchat.com@gmail.com**.
