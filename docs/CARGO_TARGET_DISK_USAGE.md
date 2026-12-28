# Cargo 編譯快取與磁碟空間管理指南

本文件說明本專案在 Windows（MSVC 工具鏈）本機開發時，`target/debug` 快速膨脹的原因、已於 [Cargo.toml](../Cargo.toml) 套用的防護設定，以及日常清理與除錯時覆蓋設定的方式。

---

## 1. 問題背景

反覆執行 `cargo clippy --workspace --all-targets` 與 `cargo test`（特別是 `workflows` 的整合測試）後，`target/debug` 曾於 4 天內累積至 **175,040 MB（約 171 GiB）**，導致 D: 磁碟僅剩約 50 GB 可用。

| 目錄 | 膨脹時大小 | 主要內容 |
| :--- | ---: | :--- |
| `target/debug/build/workflows/` | 119,625 MB | 185 個 hash 目錄；45 個 `.pdb`（各約 540 MB）、45 個測試 `.exe`、17 個 `libworkflows-*.rlib`（各約 800 MB） |
| `target/debug/incremental/` | 53,785 MB | 705 個增量編譯目錄，`workflows-*` 單一目錄即約 900 MB |
| `target/debug` 頂層 | ~2,300 MB | `api.pdb`、`worker.pdb`、`libapi.rlib`、執行檔 |

---

## 2. 成因分析

1. **Windows MSVC 除錯符號極大**：`crates/workflows/tests/` 下 4 個整合測試（`activity_tests.rs`、`chaos_workflow_tests.rs`、`replay_tests.rs`、`temporal_e2e.rs`）連結了 Temporal SDK、Rig、SeaORM 等大量依賴；在預設 `debug = 2`（完整除錯資訊）下，單一 `temporal_e2e-*.pdb` 可達 **732 MB**。
2. **每次建置產生新 hash 目錄**：Cargo 的 fingerprint 包含 `CLIPPY_ARGS`、rustc 版本、rustflags、features 與來源檔案 mtime；程式一修改，或於 `cargo build` / `cargo clippy` / `cargo test` 之間切換，就會為每個測試目標重新產生一組全新的 `build/workflows/<hash>/out` 產物，舊目錄不會被覆蓋。
3. **Cargo 自動 GC 未涵蓋這些目錄**：Cargo 1.100 的自動回收會清理舊的 `target/debug/deps/`，但不會清理 `build/<pkg>/<hash>/out` 與累積的 `incremental/`，因此即使 `deps/` 已被清空，磁碟仍持續被舊 PDB 與增量快取佔滿。
4. **原本只有 release profile 有防護**：[Cargo.toml](../Cargo.toml) 原先僅設定 `[profile.release] strip = "symbols"`，`dev` / `test` profile 未做任何限制，而 CI 在本機重現的正是 `dev` / `test` 建置。

> CI（[.github/workflows/ci.yml](../.github/workflows/ci.yml)）執行於 Ubuntu + `Swatinem/rust-cache`，Linux ELF 的除錯資訊遠小於 Windows PDB，且每次為全新 checkout，故不受此問題影響。

---

## 3. 已套用的設定

[Cargo.toml](../Cargo.toml) 新增：

```toml
[profile.dev]
debug = "line-tables-only"
incremental = false

[profile.test]
debug = "line-tables-only"
incremental = false
```

- `debug = "line-tables-only"`：只保留行號對應表（-C debuginfo=1），仍可從 panic / 堆疊追蹤取得原始碼行號，但大幅縮減 PDB 體積。
- `incremental = false`：關閉增量編譯，避免每次修改都累積約 900 MB 的 `workflows` 增量快取；對此種大型 workspace 也常較穩定且更快。
- `[profile.test]` 明確設定，防止測試目標日後忘記跟進 `dev` 的調整。

### 實測效果（Windows MSVC）

| 項目 | 調整前 | 調整後 |
| :--- | ---: | ---: |
| `cargo clean` 釋放 | — | 82,614 個檔案 / **173.1 GiB** |
| `cargo test -p workflows --no-run` 後 `target/debug` | 175,040 MB | **3,278 MB**（約 ↓98%） |
| `target/debug/incremental` | 53,785 MB | **0 MB** |
| 最大單一 `.pdb` | 732 MB | 245 MB |

---

## 4. 日常操作指引

### 4.1 釋放空間

```powershell
# 最徹底：清除整個 target（會連 release 一併清除）
cargo clean

# 只清除累積最多的 workflows（保留其他 crate 快取）
cargo clean -p workflows

# 查看目前占用（Windows PowerShell）
Get-ChildItem target/debug -Recurse -File |
  Measure-Object -Property Length -Sum |
  ForEach-Object { "{0:N1} MB" -f ($_.Sum / 1MB) }
```

> 不建議手動刪除 `target/debug/build/workflows/*`，因難以判定哪個 hash 是目前仍在使用；使用 `cargo clean` 最安全。

### 4.2 需要完整除錯符號時（暫時覆蓋，不必改檔）

```powershell
$env:CARGO_PROFILE_DEV_DEBUG = "full"
$env:CARGO_PROFILE_TEST_DEBUG = "full"
cargo test -p workflows --no-run
```

若想進一步壓到最小（完全不產 PDB，堆疊只剩函式名稱）：

```powershell
$env:CARGO_PROFILE_DEV_DEBUG = "0"
$env:CARGO_PROFILE_TEST_DEBUG = "0"
```

也可直接修改 [Cargo.toml](../Cargo.toml) 的兩處 `debug` 值；改完記得 `cargo clean -p workflows` 讓舊 PDB 消失。

### 4.3 其他磁碟配置

若本機磁碟配置不均，可透過 `.cargo/config.toml` 或環境變數將快取移至其他磁碟（**應先套用第 3 節設定**，否則只是換位置繼續膨脹）：

```toml
# .cargo/config.toml（不納入版控）
[build]
target-dir = "D:/cargo-target"
```

```powershell
$env:CARGO_TARGET_DIR = "D:\cargo-target"
```

---

## 5. 建議開發習慣

- 避免在本機反覆對 `--all-targets` 執行 `cargo clippy`；若需頻繁檢查，完成後執行 `cargo clean -p workflows`。
- 定期觀察 `target/debug` 大小，特別是在多次修改 `crates/workflows/tests/` 之後。
- CI 與 Docker 多階段建置（[Dockerfile](../Dockerfile) 使用 `cargo-chef`）不受本機 `dev` / `test` profile 設定影響；`[profile.release] strip = "symbols"` 與 `lto = "thin"` 維持不變。
