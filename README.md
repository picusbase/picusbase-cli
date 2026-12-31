# picusbase CLI

CLI để scaffold, build, deploy và quản lý Compute Functions trên nền tảng Picus.

## Cài đặt

```bash
curl -sSf https://raw.githubusercontent.com/picusbase/picusbase-cli/main/install.sh | sh
```

Script tự phát hiện OS/arch và tải binary phù hợp (`macos-aarch64`, `macos-x86_64`, `linux-x86_64`, `linux-aarch64`).

**Build từ source** (cần Rust toolchain):

```bash
cargo install --git https://github.com/picusbase/picusbase-cli.git picusbase
```

Kiểm tra và cập nhật lên phiên bản mới nhất:

```bash
picusbase --version
picusbase upgrade
```

## Cấu hình

Đăng nhập bằng personal access token (PAT `pbpat_...`, tạo tại Console → System Admin → Access Tokens). `--default-url` là URL Console gốc:

```bash
picusbase config set \
  --profile default \
  --default-url http://console.picusbase.localhost \
  --default-project-ref <project_ref> \
  --personal-token <pbpat_...>

picusbase config use default
picusbase config show
picusbase function list
```

Có PAT, CLI đổi lấy access token và đi qua console-api. Không có PAT, `--default-url` là Compute Control Plane (`http://localhost:4080/api`, cần port-forward). Config file được ghi quyền 0600.

Thứ tự ưu tiên resolve: flag CLI → biến môi trường `PICUSBASE_*` → config file → default.

## Workflow phổ biến

### 1. Scaffold function mới

```bash
picusbase init functions <domain> <function-id> --language javascript --name "My Function"
```

Ba lane hỗ trợ:

| Flag | Lane | File chính |
|---|---|---|
| (bỏ trống) hoặc `--language rust` | Rust (native-v1) | `src/lib.rs`, `src/bin/native_worker.rs` |
| `--language javascript` | JavaScript | `src/index.mjs` |
| `--language python` | Python | `src/handler.py` |

### Function Rust (native-v1)

`init` sinh một crate độc lập (có `[workspace]` rỗng) dùng `picusbase-function-sdk = "0.1"` từ crates.io, nên chạy được ở bất kỳ thư mục nào, không cần monorepo. Cần `picus.toml`, `Cargo.toml` và `src/bin/native_worker.rs`. Build chạy trong Docker (Linux) nên cần Docker đang chạy. Dependency từ crates.io không cần gì thêm. Dependency kiểu `path` (kể cả bắc cầu) và workspace cha được mount vào container, nên phải cùng nằm dưới một thư mục (ví dụ `sdk/` cạnh `functions/` của bundle). Kết quả build nằm ở `functions/target/`. Đặt `PICUSBASE_NATIVE_BUILD_PLATFORM` (vd `linux/amd64`) khi nền tảng đích khác kiến trúc máy build.

### 2. Build

```bash
picusbase function build --path . --release
```

### 3. Deploy

```bash
picusbase deploy functions --rebuild
```

Deploy nhiều function từ thư mục cha:

```bash
picusbase deploy functions func-a func-b
```

Upload thủ công artifact đã build:

```bash
picusbase function upload \
  --id my-function \
  --file ./artifact.tar.gz \
  --runtime-class javascript-v1
```

### 3b. Deploy cả bundle (`deploy schema`)

```bash
picusbase deploy schema --path <bundle> --project-ref <ref>
```

Role, entity, function, automation và AI agent của bundle. Chạy lại được.

| Cờ | Tác dụng |
|---|---|
| `--dry-run` (`--plan`) | Không ghi gì: kiểm tra bundle, liệt kê cái nào mới / đã có |
| `--keep-going` | Một function lỗi thì vẫn deploy các function còn lại, báo mọi lỗi ở cuối |
| `--skip-functions` | Bỏ qua `functions/` |
| `--no-publish` | Chỉ tạo bản nháp entity |
| `--confirm-large-table` | Cho thêm khoá không trùng (`unique`) vào bảng trên 1.000.000 dòng; bảng bị chặn ghi trong lúc dựng |

Function Rust được kiểm tra trước khi ghi gì (`native_worker.rs`, path dependency trong `Cargo.toml`, Docker). Bundle có function không build được thì dừng khi chưa deploy gì.

### 4. Chạy nhanh (smoke test)

```bash
picusbase \
  --executor-url http://localhost:4396 \
  --project-ref <project_ref> \
  --user-id smoke \
  --user-role authenticated \
  function run --id <function-id> --params '{"key":"value"}'
```

### 5. Route binding

`deploy` tự tạo route từ `openapi.yaml`. Thêm/xoá thủ công:

```bash
picusbase route list
picusbase route bind --function <function-id> --path /orders/{id} --method GET --auth-mode authenticated
picusbase route delete --id <binding-id>
```

### 6. Việc nền

```bash
picusbase --project-ref <ref> jobs list --status failed
picusbase --project-ref <ref> jobs retry <job-id>
picusbase --project-ref <ref> jobs cancel <job-id>
```

### 7. Lịch chạy

```bash
picusbase --project-ref <ref> schedule create --name "Morning report" --cron "0 7 * * *" --function daily_report
picusbase --project-ref <ref> schedule list
picusbase --project-ref <ref> schedule run "Morning report"
picusbase --project-ref <ref> schedule pause "Morning report"
picusbase --project-ref <ref> schedule delete "Morning report"
```

Function cần route `POST /functions/<mã>/execute` với `auth_mode` là `internal` hoặc `user_or_internal`. Giờ của `--cron` tính theo `--time-zone`, mặc định `Asia/Ho_Chi_Minh`.

### 8. Nhật ký thao tác

```bash
picusbase --project-ref <ref> audit list --since 24h
picusbase --project-ref <ref> audit list --since 7d --result denied
```

## Biến môi trường

| Biến | Mô tả |
|---|---|
| `PICUSBASE_URL` | Base URL của API |
| `PICUSBASE_PROJECT_REF` | Project ref mặc định |
| `PICUSBASE_EXECUTOR_URL` | URL của HTTP worker |
| `PICUSBASE_PERSONAL_TOKEN` | Personal access token |
| `PICUSBASE_AUTH_TOKEN` | Bearer token cho `function run --executor-url` |
| `PICUSBASE_USER_ID` | User ID (dev bypass) |
| `PICUSBASE_PROFILE` | Profile được chọn |

## Examples

Thư mục `examples/` chứa sample function minh họa guest ABI:

- `hello-world/` — Rust function đơn giản
- `calculator/` — parse input, trả kết quả phép tính
- `count_error_logs/` — dùng `host::query_read_only()`
