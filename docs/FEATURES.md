# Tính năng

## Đã có (v0.1.0)

- [x] Hook Claude Code: SessionStart, UserPromptSubmit, PostToolUse, SessionEnd (đóng gói thành plugin)
- [x] Worker chạy nền trên 127.0.0.1, tự khởi động khi hook chạy lần đầu
- [x] Hàng đợi bền vững trong SQLite, xử lý theo lô, thử lại có giới hạn
- [x] Nén bằng Claude với structured outputs và cơ chế fallback khi bị từ chối
- [x] Observations có loại, tiêu đề, diễn giải, facts, concepts, files
- [x] Tóm tắt mỗi phiên khi phiên kết thúc
- [x] Đưa trí nhớ vào phiên mới, có giới hạn token
- [x] Tìm kiếm toàn văn FTS5, không phân biệt dấu (tiếng Việt)
- [x] MCP tools: `search`, `timeline`, `get_observations`, `recent_sessions`
- [x] Trang web xem và tìm kiếm trí nhớ
- [x] Lọc dữ liệu riêng tư bằng thẻ `<private>`, bỏ qua tool theo cấu hình
- [x] Test (vitest), lint, CI

## Bản đồ code (đang làm)

- [x] PR 1: index code TS/TSX/JS (tree-sitter WASM), index tăng dần, `where_is`, `symbol_info`
- [x] PR 2: bản đồ feature + từ điển thuật ngữ (tiếng Việt ↔ tên code), `find_feature`, `feature_map`, `glossary`
- [x] PR 3: impact (nơi dùng chung, event, UI, route, test) + cảnh báo trùng code / chặn một lần trước khi sửa (PreToolUse)
- [x] PR 4: worker dùng chung cho mọi cửa sổ/worktree, cache parse theo nội dung, theo dõi file, `claim` / `who_is_working`, cảnh báo khi phiên khác đang sửa cùng file
- [x] PR 5: lịch sử Feature / Decision / Bug (trạng thái + các bước), đọc transcript, branch & commit, đồng bộ commit đã merge, `history`, `find_feature` kèm lịch sử, `export`
- [x] PR 8: thử trên midday (10/12 tìm đúng trong top 5, so với grep 1/12), index hàm trong object (tRPC), "dịch" câu hỏi qua từ điển, sửa index lại chậm

## Vòng đời memory (PR 9, theo [docs/research/genii-memory.md](research/genii-memory.md) mục 9)

- [x] Context đầu phiên chỉ là **mục lục**: mỗi thứ 1 dòng (đã ghim, việc đang mở, phiên gần đây, observation gần đây), chi tiết lấy qua MCP
- [x] `pinned` (MCP/CLI `pin`): luôn có trong context; `used_at`: ghi lại khi Claude đọc chi tiết
- [x] Xoá mềm: `forget` / `restore`, xoá hẳn sau 30 ngày; item đã quên cũng bị xoá cho team
- [x] `version` cho item: tăng mỗi lần sửa; khi chia sẻ qua `.agentmem`, version cao hơn thắng (không phụ thuộc đồng hồ máy)
- [x] Observation gắn `feature` của bản đồ code; project = repoId (origin URL) trong repo git
- [ ] Roll-up theo tháng (gộp summary và observation cũ), cần Claude API
- [ ] Kind `convention` trong `.agentmem/` (quy ước code của team)
- [ ] Đánh dấu item "có thể đã cũ" khi file của nó có commit mới
- [ ] Cầu nối với Genii: đẩy tóm tắt theo feature thành note `project`, đọc `preference` của Genii

## Rust (0.2)

- [x] Hook client: ~40 ms thay vì ~650 ms mỗi hook (#11)
- [x] Index code, tìm kiếm, impact, guard: index nhanh hơn ~2,4 lần, cùng kết quả (#12)
- [x] Worker + MCP: 4 phiên ~103 MB thay vì ~541 MB (#13)
- [x] Claude API qua HTTPS: nén dữ liệu, `map --label` (#14)
- [x] Plugin chạy hoàn toàn bằng binary, tự tải từ GitHub Releases, bỏ TypeScript (#15)
- [ ] Đọc profile `ant auth login` (hiện chỉ `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`)

## Vận hành cho team (kế hoạch v4)

- [x] P0.1 Test Windows qua CI (claude_pid trên Windows); log CI lỗi được giữ ở nhánh `ci-logs/<os>`
- [x] P0.2 Quét secret trước khi lưu/gửi; không bao giờ đọc nội dung file bí mật (`neverSend`)
- [x] P0.3 Cấu hình chung của team trong `.agentmem/config.json` (người dùng vẫn thắng; `neverSend`, `skipTools` cộng dồn)
- [x] P0.4 Tự ghi lịch sử: `decide`, `bug`, `record`, `update` và tool MCP `record` (không ghi trùng, lọc secret, chia sẻ ngay qua `.agentmem`)
- [x] P0.5 `.agentmem/inbox` có duyệt (`team.review`, `agent-memory review accept|reject`), giới hạn kích thước (`team.maxText`), báo item trùng tiêu đề
- [x] P1.1 Go (route net/http, gin, echo, chi, fiber, mux; test `TestX`/`t.Run`; import theo package)
- [x] P1.2 Python (FastAPI, Flask, Django `path()`; pytest; import tuyệt đối và tương đối)
- [x] P1.3 Next.js (`PAGE /x`, route handler), request `fetch`/`axios`/`requests`/`http.Get` nối với route cùng method và path (một phần P1.6 trong một repo)
- [x] P1.4 Dart/Flutter (widget, render trong `build()`, `GoRoute`, `dio`/`http`, `testWidgets`; bỏ qua file sinh tự động)
- [x] P1.5 Workspace nhiều repo (`workspace.repos` trong `.agentmem/config.json`, `where --workspace`, impact nối route backend → code web/mobile và test ở repo khác)
- [x] P1.6 Hợp đồng API: tRPC (router lồng nhau), OpenAPI `createRoute`, GraphQL (Apollo, graphene, strawberry, gqlgen, tài liệu `gql` và chuỗi Python), nối với nơi gọi trong cùng repo và qua workspace
- [x] P1.8 Map test E2E (Playwright, Cypress, Detox, Flutter integration_test, Playwright-Python) vào trang, component và feature qua điều hướng và test id
- [x] P1.9 GitHub: PR đã merge (cả squash) và issue nhãn bug vào lịch sử, `Fixes #n`, mã ticket từ tên branch (`github sync`, `github.autoSync`)
- [x] P1.10 Thấy nhau giữa các máy qua branch `agentmem/presence` (opt-in), hiện trong `who_is_working`, `agent-memory presence` và guard khi sửa file
- [x] P1.11 DevOps: .env mẫu, Dockerfile, compose, Kubernetes, CI workflow, Terraform, OpenAPI; biến môi trường nối code với nơi định nghĩa
- [x] P1.7 `impact --diff` cho cả branch/PR (Markdown, checklist test) và GitHub Action comment lên PR

## Cho team

- [x] Chia sẻ cho team trong `.agentmem/`: glossary, tên feature, lịch sử (mỗi item/bước một file, bản mới hơn thắng, không ghi đè bản mới hơn)
- [ ] Đọc PR đã merge qua GitHub API (khi merge bằng nút trên web và chưa fetch)

## Ý tưởng tiếp theo (chưa làm)

- [ ] Tìm kiếm theo ngữ nghĩa (embedding / vector)
- [ ] Gộp và dọn các observation trùng lặp
- [ ] Xuất / nhập trí nhớ (JSON)
- [ ] Xoá / ghim từ trang web (đã có qua MCP và CLI)

## Tính năng bạn yêu cầu thêm

<!-- Ghi các tính năng mới vào đây: mỗi tính năng một mục, kèm mô tả ngắn và tiêu chí hoàn thành. -->
