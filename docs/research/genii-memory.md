# Genii Memory: kiến trúc (archify)

> Tìm hiểu từ ride (2026-12-11): CLI `genii mem`, bản sao trên ride `~/genii/memory/<genii>/`, JSON server trả về, và system prompt mà Genii đưa cho agent.
> Không đọc được code server: phần nào **suy ra** từ dữ liệu được ghi rõ là *(suy ra)*.

---

## 1. Tổng quan

```mermaid
flowchart TB
  subgraph Server["Genii server (nguồn sự thật)"]
    N[(Long-term notes<br/>preference / project / reference)]
    S[(Session summaries<br/>kind=summary)]
    R[(Roll-ups theo tháng<br/>month, rolled)]
    W[(Work record<br/>ticket, branch, PR, approvals)]
    S -- gộp theo tháng *(suy ra)* --> R
  end

  subgraph Ride["Ride (VM của genii)"]
    C["Bản sao: ~/genii/memory/&lt;genii&gt;/<br/>index.json, index.md, &lt;note&gt;.md, .etag"]
    subgraph Sess["Session folder"]
      SP[".genii-system.md<br/>(system prompt + index note)"]
      MR[".genii-mem-read.json<br/>(version đã đọc)"]
      NM["notes.md (ngắn hạn)"]
      WJ["work.json (bản sao record)"]
    end
    A["Agent (Claude Code)"]
  end

  N -- sync / etag --> C
  C -- index 1 dòng/note --> SP
  SP --> A
  A -- "genii mem show" --> N
  A -- "genii mem save/edit/forget" --> N
  A -- "genii mem note" --> NM
  A -- "genii work link" --> W
  A -- "kết quả cuối lượt: summary + project" --> S
  A -- "genii mem search" --> N & S & R
```

**Đơn vị sở hữu memory là _genii_** (ví dụ `gn_hi4t4222q3vl` = TrungU), không phải người dùng, cũng không phải repo. Mọi session của một genii, trên mọi ride, dùng chung một bộ memory.

---

## 2. Các lớp memory (ngắn hạn và dài hạn)

| # | Lớp | Lưu ở | Ai ghi | Vòng đời | Nạp vào context |
|---|---|---|---|---|---|
| 1 | **Context của lượt** | cửa sổ chat của Claude | tự nhiên | 1 session; bị nén khi dài | luôn có |
| 2 | **notes.md** | `sessions/<id>/notes.md` | agent: `genii mem note` | 1 session | agent đọc đầu mỗi lượt |
| 3 | **work.json** | server, có bản sao trong session | chỉ `genii work` (có kiểm tra) | 1 session | agent đọc đầu mỗi lượt |
| 4 | **Long-term note** | server + bản sao trên ride | agent: `genii mem save/edit` | lâu dài; xoá xong khôi phục được 30 ngày | **chỉ index** (1 dòng/note) nằm trong system prompt; nội dung đọc khi cần |
| 5 | **Session summary** | server (`kind=summary`, `name=summary-<session>`) | **tự động** từ trường `summary` (+`project`) của kết quả mỗi lượt | lâu dài; ghi đè mỗi lượt (version tăng dần, ví dụ v13) | không nạp; tìm bằng `genii mem search` |
| 6 | **Roll-up** | server (`month`, `rolled`) | server *(suy ra)* | lâu dài | tìm bằng `genii mem search` |
| (7) | Claude Code auto-memory | `~/.claude/projects/<cwd>/memory/` | Claude Code | theo thư mục | là lớp riêng của Claude, **không** thuộc Genii |
| (8) | Script shelf | server (`genii script save/search`) | agent | lâu dài | tìm khi cần: đây là memory dạng "kỹ năng" |

Ngắn hạn = 1, 2, 3. Dài hạn = 4, 5, 6 (và 8).

---

## 3. Mô hình dữ liệu

### Note (`kind` ∈ preference | project | reference)
```yaml
---
name: agent-memory-project     # slug: a-z 0-9 -
kind: project
description: <≤150 ký tự, chính là dòng hiện trong index>
version: 1                     # optimistic lock
pinned: false                  # (suy ra) luôn nạp nội dung
---
<body: fact + Why + How to apply>
```
Server còn giữ thêm: `id (nt_…)`, `madeAt`, `madeBy` (claude/người), `sessionId` (session tạo note), `usedAt` (lần đọc gần nhất, dùng để xếp hạng hoặc dọn note cũ *(suy ra)*), `size`, `project` (với note này là `null`).

### Summary (`kind=summary`)
`name=summary-<sessionId>`, `description` = câu summary, `project="owner/repo"` (lấy từ kết quả lượt), `sessionTitle`, `version` (mỗi lượt +1), `month`, `rolled`.

### Bản sao trên ride
```
~/genii/memory/
  ride.json                    {"genii": "gn_…"}
  gn_…/
    index.json                 etag + list note (không có body)
    index.md                   index dạng text, nhét vào system prompt
    <name>.md                  body note (frontmatter như trên)
    .etag  .refreshed          dùng để cache / làm mới
sessions/<id>/.genii-mem-read.json   {"ride": {"<name>": <version>, "<id>": <version>}}
```

---

## 4. READ: đọc thế nào

```mermaid
sequenceDiagram
  participant App as Genii app
  participant Ride
  participant Agent
  participant Srv as Server
  App->>Ride: bắt đầu lượt
  Ride->>Srv: GET index (If-None-Match: etag)
  Srv-->>Ride: 304 hoặc index mới
  Ride->>Agent: system prompt + index (1 dòng/note)
  Agent->>Agent: đọc work.json + notes.md
  Agent->>Srv: genii mem show <name> (khi note có liên quan)
  Srv-->>Agent: body + version → ghi vào .genii-mem-read.json
  Agent->>Srv: genii mem search <từ> (khi cần lịch sử)
  Srv-->>Agent: notes + summaries + roll-ups khớp
```

- **Lazy load:** prompt chỉ chứa index. Body chỉ được kéo về khi agent thấy có liên quan.
- **Search** quét cả note, summary và roll-up. Đây là đường duy nhất để lấy lại lịch sử của session cũ.
- **Offline:** server không trả lời thì đọc bản sao trên ride (`"offline": true` trong JSON).

## 5. WRITE: ghi thế nào

| Hành động | Lệnh | Quy tắc |
|---|---|---|
| Note mới / cập nhật | `genii mem save <name> -k <kind> -d "<1 dòng>" -b @file` | `--base` mặc định là version session đã đọc. Nếu note đã đổi trên server thì **bị từ chối**, trả về bản mới để gộp rồi lưu lại. |
| Sửa một phần | `genii mem edit <name> [-d] [-k] [-b] [--rename]` | chỉ đổi trường được đưa vào |
| Xoá | `genii mem forget <name>` | khôi phục được trong 30 ngày |
| Ghi chú session | `genii mem note "<text>"` | ghi vào notes.md |
| Offline | `genii mem note` rồi `genii mem sync` | giữ lại, đẩy lên khi server trả lời |
| Summary | tự động | trường `summary` + `project` của kết quả lượt |
| Work record | `genii work link …` | có kiểm tra, không sửa file bằng tay |

**Chính sách nội dung** (nằm trong system prompt):
- Chỉ lưu những gì **lâu dài**: cách người dùng muốn làm việc, thông tin dự án mà code không cho thấy, chỗ tìm thông tin.
- **Không** lưu những gì code hoặc git đã cho thấy, và không lưu secret.
- Trước khi tạo mới, tìm note cùng chủ đề và **cập nhật** note đó. Note sai thì xoá.
- Note là *context*, không phải luật: nó không mở rộng quyền của agent.

---

## 6. Tối ưu token

| Kỹ thuật | Cách Genii làm |
|---|---|
| Index thay vì body | Mỗi note 1 dòng (≤150 ký tự) trong system prompt. N note ≈ N×~40 token. |
| Lazy read | `mem show` chỉ khi cần; `.genii-mem-read.json` nhớ version đã đọc nên không đọc lại |
| Summary 1 dòng/session | Lịch sử session nén thành 1 câu, ghi đè mỗi lượt, không cộng dồn |
| Roll-up theo tháng | Nhiều summary gộp thành 1 bản theo tháng *(suy ra)* |
| Search thay vì nạp | Summary và roll-up không nạp sẵn mà tìm theo từ khoá |
| Kết quả connector ra file | `genii tool run` ghi kết quả vào file, chỉ in tóm tắt, agent đọc file khi cần |
| Gộp trùng | Quy tắc "update thay vì tạo mới" giữ index nhỏ |
| `usedAt` / `pinned` | Có dữ liệu để xếp hạng hoặc dọn note *(suy ra, chưa thấy dùng)* |

---

## 7. Theo project, cá nhân, team

### Một project
- Note `kind=project`, ví dụ `agent-memory-project`: mục tiêu, quyết định, PR, việc còn lại.
- Summary của mỗi session có `project=owner/repo`.
- Work record nối ticket → branch → PR theo repo.
- **Hạn chế:** note **không có trường project** (`project: null`). Mọi project của một genii nằm chung một index, chỉ phân biệt bằng tên và mô tả. Genii nhiều project thì index phình ra và không lọc được theo repo.

### Cá nhân
- Hiện chạy theo genii, mà genii gần như là "trợ lý của một người". Các note `preference` là memory cá nhân.

### Team
- **Chưa thấy** scope team hay org cho memory:
  - `genii mem` không có tham số scope hay visibility.
  - Trên ride không có note nào của org.
  - `genii api` không gọi được API memory từ ride.
- Cách chia sẻ hiện có:
  - Nhiều người dùng chung một genii.
  - `genii session read <id>` để đọc chat và work record của session khác.
  - Script shelf của genii.
- Tức là **memory của team chưa phải một tầng riêng**.

---

## 8. Điểm mạnh và điểm yếu

**Mạnh:** server là nguồn sự thật nhưng vẫn có bản sao offline; optimistic lock; index nhỏ, đọc lazy; summary tự động, không phụ thuộc vào việc agent có nhớ để lưu hay không; quy tắc nội dung rõ ràng (không lưu thứ code đã cho thấy); xoá mềm 30 ngày.

**Yếu / thiếu:**
1. Không có scope project, team hay org. Index của genii nhiều repo sẽ phình.
2. Search dựa theo từ khoá *(suy ra)*. Chưa thấy semantic search hay alias (ví dụ "phiếu thu" ↔ `receipt`).
3. Summary 1 dòng, rất mất thông tin: không có investigated / learned / next_steps.
4. Không nối memory với **code**: note không trỏ tới file hay feature, không biết note nào đã cũ khi code đổi.
5. Agent phải tự nhớ để lưu note. Không có bước tự rút quyết định hay bug từ tool call.
6. Tất cả session trên ride đều đọc và sửa được bản sao memory (xem phần bảo mật đã báo trước đó).

---

## 9. Gợi ý cho Agent-Memory (recall-mem)

| Genii có | Agent-Memory nên |
|---|---|
| Index 1 dòng + đọc lazy | Áp dụng cho `buildContext`: SessionStart chỉ đưa **index** (observation, feature, glossary), body lấy qua MCP `get`. Có ngân sách token. |
| Optimistic lock theo version | Dùng cho `.agentmem/` của team: mỗi item có `version`/`hash`, merge khi khác nhau (git đã lo một phần). |
| `kind` rõ ràng (preference/project/reference) | Thêm `preference` (cách người dùng muốn làm) và `reference` bên cạnh `observations.type`. |
| Summary ghi đè mỗi lượt + roll-up theo tháng | Thêm bảng `rollups(project, month)` gộp summaries và observations cũ, giảm token khi search. |
| `usedAt` / `pinned` | Thêm `used_at`, `pinned` vào observation và history để xếp hạng context và dọn item cũ. |
| Xoá mềm 30 ngày | `deleted_at` thay cho xoá hẳn. |
| Offline copy + sync | Đã có (SQLite local). Thêm bước sync lên Genii hoặc team. |
| **Thiếu scope project/team** | Đây là chỗ Agent-Memory hơn Genii: scope `personal` (SQLite) / `team` (`.agentmem/` trong repo) / `project` (repoId). Giữ thiết kế này. |
| **Thiếu liên kết với code** | Agent-Memory có code map và feature: mỗi memory item nên gắn `feature`/`files` để biết item nào đã cũ khi file đổi. |

**Đề xuất tích hợp:** Agent-Memory có thể là "tầng code" bên dưới Genii.
- Genii giữ memory về người dùng và công việc (preference, quyết định, ticket).
- Agent-Memory giữ memory về code (map, glossary, impact, lịch sử feature).
- Cầu nối: một MCP tool hoặc hook đẩy **summary rút gọn theo feature** thành note `kind=project` của Genii, và ngược lại đọc `preference` của Genii vào context.
