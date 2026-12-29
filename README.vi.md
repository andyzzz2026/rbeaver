<div align="center">

<img src="crates/rbeaver-app/assets/rbeaver.svg" alt="RBeaver Icon" width="120" />

<h1>RBeaver</h1>

<p><strong>Database IDE desktop siêu nhẹ, tối ưu bộ nhớ, viết thuần bằng Rust và GPUI.</strong></p>

<p>
  <a href="README.md">English</a> • <strong>Tiếng Việt</strong>
</p>

<p>
  <img src="https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-0078D6?style=flat-square&logo=windows&logoColor=white" alt="Platform: Windows 10/11 (x64)" />
  <img src="https://img.shields.io/badge/Language-Rust%202024-DEA584?style=flat-square&logo=rust&logoColor=black" alt="Language: Rust 2024" />
  <img src="https://img.shields.io/badge/UI-GPUI%20(DirectX%2011)-6C5CE7?style=flat-square" alt="UI: GPUI (DirectX 11)" />
  <img src="https://img.shields.io/badge/Binary%20Size-~33.5%20MB-22B8E6?style=flat-square" alt="Binary Size: ~33.5 MB" />
  <img src="https://img.shields.io/badge/Idle%20RAM-~66%20MB-2ECC71?style=flat-square" alt="Idle RAM: ~66 MB" />
  <img src="https://img.shields.io/badge/Databases-MySQL%20%7C%20MariaDB%20%7C%20PostgreSQL-E67E22?style=flat-square" alt="Databases: MySQL | MariaDB | PostgreSQL" />
  <img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-34495E?style=flat-square" alt="License: MIT / Apache-2.0" />
</p>

<p>
  <a href="#hướng-dẫn-sử-dụng-nhanh">
    <img src="https://img.shields.io/badge/B%E1%BA%AFt%20%C4%91%E1%BA%A7u%20nhanh-Quick%20Start-22B8E6?style=for-the-badge" alt="Bắt đầu nhanh" />
  </a>
  &nbsp;&nbsp;
  <a href="#hướng-dẫn-tự-build-từ-mã-nguồn">
    <img src="https://img.shields.io/badge/T%E1%BB%B1%20Build%20t%E1%BB%AB%20m%C3%A3%20ngu%E1%BB%93n-Rust%202024-2ECC71?style=for-the-badge&logo=rust&logoColor=white" alt="Tự Build từ mã nguồn" />
  </a>
</p>

<p>
  <sub>Chỉ 1 file <code>.exe</code> độc lập • Không JVM, không Electron • <a href="https://github.com/andyzzz2026/rbeaver/releases">Xem tất cả bản phát hành (Releases)</a></sub>
</p>

</div>

---

## Giới thiệu

**RBeaver** (**R**ust + D**Beaver**) là một Database IDE desktop nhanh và siêu nhẹ, lấy cảm hứng từ trải nghiệm làm việc quen thuộc của **DBeaver**, nhưng được xây dựng lại hoàn toàn bằng **Rust** kết hợp **GPUI** (`gpui-kit` / `gpui-component`, tăng tốc phần cứng qua DirectX 11 trên Windows).

Dự án không phụ thuộc JVM, Eclipse RCP hay Electron/WebView, nhờ đó biên dịch ra duy nhất một file thực thi native gọn nhẹ, khởi động gần như tức thì, tiêu thụ ít RAM và giải phóng bộ nhớ ngay lập tức theo cơ chế RAII khi đóng tab. RBeaver tập trung tối ưu cho nhu cầu truy vấn và thao tác cơ sở dữ liệu hằng ngày — nhẹ hơn rất nhiều nhưng có chủ đích **ít tính năng hơn DBeaver** để giữ ứng dụng luôn gọn và mượt.

### Tính năng nổi bật

- **Driver thuần Rust & SSH Tunnel tích hợp sẵn**: Hỗ trợ trực tiếp **MySQL**, **MariaDB** và **PostgreSQL** (`mysql_async`, `tokio-postgres`, `rustls`) cùng **SSH Tunnel** thuần Rust (`russh`, hỗ trợ mật khẩu và Private Key) — không cần tải JDBC hay cài đặt runtime bên ngoài.
- **Không bao giờ treo giao diện (Zero UI Blocking)**: Mọi truy vấn DB, kết nối TLS/SSH và thao tác SQLite đều chạy trên Tokio runtime nền riêng biệt (`TokioBridge`), hỗ trợ hủy truy vấn phía server (`KILL QUERY` / `CancelToken`).
- **Trình soạn thảo SQL đa tab & IntelliSense thông minh**:
  - Gợi ý SQL theo ngữ cảnh mệnh đề (`Ctrl+Space` và ký tự `.`), giữ nguyên kiểu chữ hoa/thường và tự điền ngay khi chỉ có 1 kết quả khớp chính xác.
  - Phân tích phạm vi bảng và **forward-alias** trên `FROM`, `JOIN`, CTE (`WITH`) và subquery (ví dụ: gõ `u.` trước `FROM users u` vẫn gợi ý đúng các cột của bảng `users`).
  - Bộ nhớ đệm metadata dạng LRU tải lười (lazy-load), dùng chung cho cả SQL Editor và thanh lọc SQL của Data Grid.
- **Data Grid ảo hóa & tối ưu bộ nhớ**:
  - Lưu trữ kết quả truy vấn theo dạng cột nén (`ColumnBuffer` với `Vec` định kiểu và `CompactString`) thay vì `Vec<Vec<String>>`.
  - Mặc định phân trang streaming **200 dòng** mỗi lượt để tránh tràn RAM khi mở bảng lớn.
  - Hỗ trợ sắp xếp phía server, thanh lọc SQL, bảng **Value Inspector** xem chi tiết ô, xuất dữ liệu và chỉnh sửa trực tiếp trên lưới.
- **An toàn tối đa cho môi trường Production**:
  - Chế độ **Read-Only** theo từng kết nối và gắn nhãn môi trường (**Local**, **Dev**, **Staging**, **Production**).
  - Bắt buộc hiển thị **SQL Preview** trước khi thực thi mọi thao tác sửa dữ liệu (`UPDATE`/`INSERT`/`DELETE`) hoặc thay đổi cấu trúc bảng (`ALTER TABLE`/`CREATE INDEX`).
  - Mật khẩu và khóa SSH được lưu riêng trong **OS Keyring** (Windows Credential Manager), tuyệt đối không lưu plain-text trong SQLite.
- **Thiết kế bảng trực quan & Quản lý Transaction**: Xem đối tượng database, chỉnh sửa cột/index với DDL SQL Preview, xem **Explain Plan** và điều khiển transaction (`Auto-Commit`, `Commit`, `Rollback`).
- **Kiến trúc mở rộng External Driver**: Đã xây dựng sẵn nền tảng driver chạy ngoài tiến trình qua JSON-RPC ([`docs/EXTERNAL_DRIVERS.md`](docs/EXTERNAL_DRIVERS.md)) để mở rộng cho **MSSQL**, **Oracle**, **ClickHouse**, **DuckDB** mà không làm phình to file thực thi chính.

---

## Benchmarks so sánh với DBeaver

Số liệu được đo thực tế trên cùng một hệ thống (**Windows 11 Pro**, CPU **AMD Ryzen 7 PRO 5850U**, 16 GB RAM) giữa bản Release của **RBeaver** (`target\release\rbeaver.exe`) và **DBeaver `26.2.5.2`** (`%LOCALAPPDATA%\DBeaver\dbeaver.exe`) khi khởi động lạnh và ở trạng thái mở cửa sổ chính (idle, chưa chạy truy vấn):

| Tiêu chí | RBeaver `v0.1.0` | DBeaver `26.2.5.2` | Ghi chú / Chênh lệch |
| :--- | :---: | :---: | :--- |
| **Dung lượng cài đặt / file `.exe`** | **33.50 MB** (`1` file) | 322.76 MB (`2,804` files) | Nhỏ gọn hơn **~9.6x** (~90% dung lượng ổ đĩa) |
| **Thời gian khởi động (tới cửa sổ chính)** | **233 ms** (`~0.23 giây`) | 15,800 ms (`~15.8 giây`) | Nhanh hơn **~68x** *(splash DBeaver ở ~1.36 giây)* |
| **RAM (Working Set — Idle)** | **66.12 MB** | 353.98 MB | Nhẹ hơn **~5.4x** (~81% ít RAM hơn) |
| **RAM (Private Bytes — Idle)** | **59.25 MB** | 392.96 MB | Ít hơn **~6.6x** (~85% bộ nhớ riêng tư) |
| **Số Handles** | **424** | 1,486 | Ít hơn **~3.5x** tài nguyên hệ thống |
| **Số Threads** | **45** | 97 | Ít hơn **~2.2x** luồng chạy nền |
| **Kiến trúc & Runtime** | **Rust + GPUI (DirectX 11)** | Eclipse RCP + JVM tích hợp | Không JVM, không giật khựng do GC |

> **Lưu ý**: Mức ~66 MB Working Set ở trạng thái idle của RBeaver đã bao gồm phần nền GPU DirectX 11 của GPUI và bộ cấp phát bộ nhớ `mimalloc`. Trong bài đo bộ nhớ columnar tích hợp (`cargo run --release -p rbeaver-core --example memory_bench`), việc giữ **50,000 dòng** trên 5 tab kèm cache 40 bảng chỉ tốn thêm **+7.91 MB** RAM (~87% được giải phóng ngay khi đóng tab). Con số thực tế có thể dao động nhẹ tùy driver đồ họa, số tab mở sẵn và trạng thái hệ điều hành.

### Tự kiểm chứng trên máy của bạn

Bạn có thể chạy đoạn lệnh PowerShell sau để đo trực tiếp dung lượng và mức tiêu thụ tài nguyên của cả hai ứng dụng trên máy của mình:

```powershell
# Kiểm tra dung lượng chiếm dụng trên ổ đĩa
$rb = Get-Item ".\target\release\rbeaver.exe"
$db = Get-ChildItem "$env:LOCALAPPDATA\DBeaver" -File -Recurse | Measure-Object -Property Length -Sum
[PSCustomObject]@{ App = 'RBeaver'; Files = 1; Size_MB = [math]::Round($rb.Length / 1MB, 2) },
[PSCustomObject]@{ App = 'DBeaver'; Files = $db.Count; Size_MB = [math]::Round($db.Sum / 1MB, 2) } |
    Format-Table -AutoSize

# Kiểm tra RAM, Handles và Threads khi cả hai ứng dụng đang mở
Get-Process -Name rbeaver, dbeaver -ErrorAction SilentlyContinue |
    Select-Object Name,
        @{N='WS_MB';E={[math]::Round($_.WorkingSet64 / 1MB, 2)}},
        @{N='Private_MB';E={[math]::Round($_.PrivateMemorySize64 / 1MB, 2)}},
        Handles,
        @{N='Threads';E={$_.Threads.Count}} |
    Format-Table -AutoSize
```

---

## So sánh tính năng & Đánh đổi: RBeaver vs DBeaver

RBeaver được thiết kế **nhẹ và tinh gọn hơn** DBeaver một cách có chủ đích. Ứng dụng tập trung làm thật tốt các tác vụ truy vấn SQL, duyệt dữ liệu và chỉnh sửa an toàn hằng ngày, đổi lại sẽ **ít tính năng hơn DBeaver** ở các mảng chuyên sâu hoặc hệ sinh thái plugin:

| Hạng mục | RBeaver `v0.1.0` | DBeaver Community | Ghi chú / Đánh đổi |
| :--- | :---: | :---: | :--- |
| **Tốc độ mở & Mức tiêu thụ RAM** | **Siêu nhẹ (~66 MB RAM, <0.3 giây)** | Nặng (~350+ MB RAM, ~15 giây) | RBeaver vượt trội về độ nhẹ và tốc độ |
| **Đóng gói & Cài đặt** | **1 file `.exe` duy nhất (33.5 MB)** | Bộ cài / ~323 MB + JVM đi kèm | Không cần cài Java hay runtime phụ |
| **Hệ quản trị CSDL tích hợp sẵn** | MySQL, MariaDB, PostgreSQL | **80+ CSDL** (qua JDBC) | DBeaver hỗ trợ nhiều loại DB hơn rất nhiều |
| **SQL Editor & Auto-Complete** | Hiểu ngữ cảnh & forward-alias | Đầy đủ + template/macro | Cả hai đều đáp ứng tốt việc viết SQL hằng ngày |
| **Data Grid, Lọc & Sửa trực tiếp** | Ảo hóa (mặc định 200 dòng) + SQL Preview | Đầy đủ + nhóm cột, tính toán, spatial viewer | DBeaver có nhiều trình xem chuyên biệt hơn |
| **SSH Tunnel & TLS** | Tích hợp thuần Rust (`russh` / `rustls`) | Tích hợp sẵn (JSch / SSHJ) | Cả hai hỗ trợ mật khẩu & Private Key |
| **Bảo vệ Production** | Read-Only + Env Tags + bắt buộc SQL Preview | Phân loại kết nối + hộp thoại xác nhận | RBeaver đặt an toàn lên hàng đầu ngay từ thiết kế |
| **Sơ đồ quan hệ (ER Diagram)** | Chưa có | **Có sẵn** | Dùng DBeaver nếu cần vẽ/xem sơ đồ ERD |
| **Data Transfer / Migration Wizard** | Xuất dữ liệu cơ bản | **Wizard import/export & chuyển đổi giữa các DB** | DBeaver mạnh hơn nhiều cho tác vụ ETL/migrate |
| **Mock Data, Git, Plugin mở rộng** | Chưa có | **Hệ sinh thái plugin Eclipse phong phú** | DBeaver phù hợp nhu cầu doanh nghiệp & nâng cao |

- **Nên chọn RBeaver** khi bạn làm việc chủ yếu với **MySQL / MariaDB / PostgreSQL** và muốn một công cụ native mở lên trong chớp mắt, tốn ít RAM để chạy song song với IDE và trình duyệt.
- **Nên chọn DBeaver** khi bạn cần kết nối **nhiều loại cơ sở dữ liệu** (Oracle, MSSQL, SQLite, ClickHouse, Snowflake, NoSQL...), vẽ **ER Diagram**, chạy **Data Transfer Wizard** phức tạp hoặc dùng các plugin nâng cao.

---

## Hướng dẫn sử dụng nhanh

1. Tự build hoặc tải file `rbeaver.exe` và mở chạy trực tiếp — không cần cài đặt hay cấu hình JVM.
2. Nhấn **New Connection** để tạo kết nối **MySQL**, **MariaDB** hoặc **PostgreSQL** (tùy chọn bật **TLS**, **SSH Tunnel**, **Read-Only** và gắn **Environment Tag**).
3. Một số phím tắt hữu ích:
   - **`Ctrl + Space`** — Bật gợi ý SQL thông minh (trong cả SQL Editor và thanh lọc Data Grid)
   - **`Ctrl + Shift + Enter`** — Chạy truy vấn và mở kết quả ở tab mới
   - **`Alt + X`** — Chạy toàn bộ SQL script
   - **`Ctrl + Shift + E`** — Xem Explain Plan
   - **`Ctrl + Shift + F`** — Format SQL
   - **`Ctrl + .`** — Hủy truy vấn đang chạy
   - **`F5`** — Làm mới Data Grid / **`F2`** — Sửa trực tiếp giá trị ô
4. Dữ liệu cục bộ (danh sách kết nối không kèm mật khẩu, lịch sử truy vấn, script đã lưu) được lưu trong SQLite tại:
   ```text
   %LOCALAPPDATA%\rbeaver\RBeaver\data\rbeaver.db
   ```
   Mật khẩu và khóa SSH được lưu bảo mật trong **OS Keyring** (Windows Credential Manager).

---

## Hướng dẫn tự Build từ mã nguồn

### Yêu cầu hệ thống

- Hệ điều hành: **Windows 10 / 11 (64-bit)** *(mã nguồn viết theo chuẩn Rust đa nền tảng, hiện kiểm thử chính trên Windows)*.

### Bước 1: Cài đặt công cụ cần thiết

1. **Git** — Tải từ [git-scm.com](https://git-scm.com/) hoặc cài nhanh qua `winget`:
   ```powershell
   winget install Git.Git
   ```

2. **Visual Studio Build Tools (C++ Build Tools + Windows 10/11 SDK)** — Bắt buộc để có MSVC linker (`link.exe`) và `rc.exe` (được `winresource` dùng để nhúng icon và metadata phiên bản vào `rbeaver.exe`):
   ```powershell
   winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   ```

3. **Rust Toolchain (`rustup`, `rustc`, `cargo`) phiên bản `>= 1.85`** — Bắt buộc tối thiểu `1.85` do `Cargo.toml` sử dụng `edition = "2024"`:
   ```powershell
   winget install Rustlang.Rustup
   ```
   Mở lại terminal sau khi cài và kiểm tra:
   ```powershell
   rustc --version
   cargo --version
   ```

4. **Các thư viện (Crates) chính** (được `cargo` tự động tải và liên kết tĩnh khi build — **không cần cài thêm thư viện C/C++ hay file DLL ngoài**):
   - `gpui-kit` (`=1.2.0`): Giao diện native tăng tốc GPU (`gpui`, `gpui-component`, `tree-sitter-sql`).
   - `tokio` (`1`), `mysql_async`, `tokio-postgres`, `rustls`, `russh`: Async runtime, driver DB thuần Rust, TLS và SSH Tunnel.
   - `rusqlite` (`bundled`), `keyring`, `compact_str`, `mimalloc`: Lưu trữ SQLite cục bộ, bảo mật OS Keyring, bộ đệm cột tiết kiệm RAM và allocator tốc độ cao.

### Bước 2: Clone mã nguồn, chạy test và biên dịch Release

```powershell
git clone https://github.com/andyzzz2026/rbeaver.git
cd rbeaver

# Kiểm tra và chạy toàn bộ test trong workspace
cargo check --workspace
cargo test --workspace

# Biên dịch bản Release (đã tối ưu opt-level="s", fat LTO, strip="symbols", panic="abort")
cargo build --release -p rbeaver-app
```

### Bước 3: Chạy file thành phẩm

```powershell
.\target\release\rbeaver.exe
```

---

## Cấu trúc mã nguồn

| Đường dẫn | Vai trò |
| :--- | :--- |
| `crates/rbeaver-core/` | Các trait lõi (`DatabaseDriver`, `DatabaseSession`), `ConnectionConfig`, bộ đệm cột `ColumnBuffer`/`ResultBatch`, bộ gợi ý SQL thuần Rust, SSH Tunnel (`russh`) và nền tảng external driver. |
| `crates/rbeaver-storage/` | Lưu trữ SQLite cục bộ (hồ sơ kết nối, lịch sử truy vấn, script) và quản lý bí mật qua OS Keyring. |
| `crates/rbeaver-driver-mysql/` | Driver MySQL & MariaDB thuần Rust xây dựng trên `mysql_async`. |
| `crates/rbeaver-driver-postgres/` | Driver PostgreSQL thuần Rust xây dựng trên `tokio-postgres` + `rustls`. |
| `crates/rbeaver-app/` | Ứng dụng desktop native bằng GPUI + `gpui-component`, `TokioBridge`, SQL Editor, Data Grid ảo hóa, Table Designer, Value Inspector và Explain View. |
| `docs/ARCHITECTURE.md` | Kiến trúc crate, nguyên tắc đa luồng, thiết kế SQL completion và quy tắc tối ưu bộ nhớ. |
| `docs/ROADMAP.md` | Tổng hợp các mốc đã hoàn thành (v0.1) và lộ trình tiếp theo. |
| `docs/EXTERNAL_DRIVERS.md` | Đặc tả giao thức external driver ngoài tiến trình (`mssql`, `oracle`, `clickhouse`, `duckdb`). |
| `docs/RELEASE.md` | Hướng dẫn build bản phát hành Windows, đóng gói và đo benchmark bộ nhớ. |

---

## Giấy phép (License)

Phát hành theo giấy phép kép **MIT** hoặc **Apache-2.0** (xem `Cargo.toml`).
