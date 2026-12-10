# Performance check: a year of sales on a low-end PC (P5-14)

Goal: with a full year of trading (about 55,000 sales, 137,000 sale lines) the POS, the dashboard and the reports must
still feel instant on the weakest restaurant PC. This file is the procedure and the place to write the timings down.

## 1. Build the test data (any PC with Python 3)

```
python3 scripts/make_year_db.py year.db          # 54,750 sales, 23 MB, about 2 s
python3 scripts/time_year_db.py year.db          # query timings + index use, OLD schema (indicative)
```
`time_year_db.py` exits 1 if a query is over the budget (default 150 ms) or full-scans a big table on a date range.
Reference run in the chat sandbox (a fast machine, old schema, median of 5):

| Query | ms |
|---|---|
| dashboard totals (month) / monthly profit | 6 |
| cash flow by month (whole year) | 23 |
| daily trend (30 days) / waiter receivables | 5-7 |
| product performance, one month | 6 |
| product performance, whole year | 105 |
| sales mix, whole year | 82 |
| sales list newest 100 (index walk) | 0.1 |
| one waiter's newest 100 | 11 |

Finding: SQLite picks `idx_sales_reversed` (only two values) rather than `idx_sales_created_at` for date ranges. It is
fast enough today, and the two whole-year product reports (80-105 ms here, so perhaps 0.3-0.6 s on a low-end PC) are the
ones to watch. If the real timings below are too slow, the fix is ONE new index on `sales(is_reversed, created_at)` (a
small migration after the UUID/money ones); do not add it before the numbers say so.

## 2. Time it in the real app (the numbers that count)

1. Back up your real data folder. Use a clean test install (or a second Windows user), not a restaurant's live data.
2. Copy `year.db` over the app's database file (see Settings > data location; the app is closed) and start the app.
   The first start migrates 55,000 sales to UUIDs and integer money: **write down how long** it takes to open the login
   screen. It must finish with no error; then run `python3 scripts/fingerprint.py <db> --scale 100` and expect clean checks.
3. On the weakest PC you have (ideally 4 GB RAM, HDD or old SSD, dual-core), use a phone stopwatch. Each action: from
   the click to the finished screen. Repeat 3 times, write the slowest.

| Action | Target | Slowest of 3 |
|---|---|---|
| Open the app to the login screen (after migration) | < 5 s | |
| Dashboard after login | < 2 s | |
| POS: open the page with 40 items | < 1 s | |
| POS: add items and complete one sale | < 1 s after Pay | |
| Sales history: open, newest rows | < 1 s | |
| Reports: current month | < 2 s | |
| Reports: whole-year cash flow | < 3 s | |
| Reports: product performance, whole year | < 3 s | |
| Month closing page | < 2 s | |
| Sync card / header badge with sync on (outbox of 190,000 rows after upgrade is NOT expected: say what you see) | UI never freezes | |
| Daily archive export of one day | < 10 s | |

4. Machine: CPU / RAM / disk type: ______   Date: ______   App build: ______
5. Anything over target: note the action and send the row. If the app freezes while the first sync pushes a year of
   history, say so: that is a sync tuning task, not a report one.
