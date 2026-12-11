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

## Cho team

- [x] Chia sẻ cho team trong `.agentmem/`: glossary, tên feature, lịch sử (mỗi item/bước một file, bản mới hơn thắng, không ghi đè bản mới hơn)
- [ ] Đọc PR đã merge qua GitHub API (khi merge bằng nút trên web và chưa fetch)

## Ý tưởng tiếp theo (chưa làm)

- [ ] Tìm kiếm theo ngữ nghĩa (embedding / vector)
- [ ] Gộp và dọn các observation trùng lặp
- [ ] Xuất / nhập trí nhớ (JSON)
- [ ] Xoá trí nhớ theo project hoặc phiên từ trang web

## Tính năng bạn yêu cầu thêm

<!-- Ghi các tính năng mới vào đây: mỗi tính năng một mục, kèm mô tả ngắn và tiêu chí hoàn thành. -->
