Repository: /tmp/bench/midday · index 20 s

| Request | grep word → files | first relevant at | tokens to list + read until found | where_is rank (no glossary) | where_is rank (glossary) | find_feature hit (glossary) | tokens where_is + find_feature | ms |
|---|---|---|---|---|---|---|---|---|
| khớp chứng từ với giao dịch | `match` → 339 | 89 | 221,028 | — | 3 | yes | 2,148 | 144 |
| xuất danh sách giao dịch | `export` → 1934 | 554 | 700,544 | — | 2 | yes | 2,298 | 96 |
| bấm giờ làm việc | `timer` → 92 | 5 | 30,584 | — | 1 | yes | 1,978 | 65 |
| tạo khách hàng mới | `customer` → 295 | 30 | 101,118 | — | 1 | yes | 1,641 | 93 |
| tạo file PDF hóa đơn | `pdf` → 118 | 70 | 236,997 | 6 | 2 | yes | 1,987 | 131 |
| tải tài liệu lên kho tài liệu | `upload` → 122 | 13 | 41,804 | — | 2 | yes | 1,522 | 75 |
| kết nối tài khoản ngân hàng | `bank` → 265 | 11 | 39,889 | — | 1 | yes | 2,046 | 168 |
| nhắc khách thanh toán hóa đơn | `reminder` → 53 | 28 | 101,858 | — | 1 | no | 2,121 | 125 |
| số tháng còn hoạt động được | `runway` → 67 | 10 | 48,175 | — | 6 | no | 1,637 | 31 |
| cập nhật tỷ giá tiền tệ | `rate` → 468 | 247 | 673,997 | — | 11 | yes | 1,760 | 54 |
| phân loại giao dịch | `category` → 210 | 7 | 26,754 | — | 2 | yes | 1,983 | 90 |
| báo cáo doanh thu | `revenue` → 116 | 13 | 71,912 | — | 2 | yes | 1,577 | 78 |

Found in top 5: grep 1/12 · where_is without glossary 0/12 · where_is with glossary 10/12 · find_feature with glossary 10/12
Tokens (all requests): grep list + reading until the first relevant file 2,294,660 · where_is + find_feature 22,698
