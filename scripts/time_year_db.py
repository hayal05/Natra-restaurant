#!/usr/bin/env python3
"""P5-14: time the hot-path queries on a database made by scripts/make_year_db.py (OLD schema, before the app migrated it)
and show whether each one uses an index. Indicative only: the app's own numbers (docs/PERFORMANCE.md, stopwatch) are the
ones that count, but a query that SCANs 55,000 rows here will be slow in the app too.

  python3 scripts/time_year_db.py year.db [--budget-ms 150] [--runs 5]
Exit 1 when a query's median is over the budget or when a big table is scanned by a date-range query.
"""
import argparse, sqlite3, statistics, time

ap = argparse.ArgumentParser()
ap.add_argument("db"); ap.add_argument("--budget-ms", type=float, default=150.0); ap.add_argument("--runs", type=int, default=5)
a = ap.parse_args()
db = sqlite3.connect(f"file:{a.db}?mode=ro", uri=True)
last = db.execute("SELECT max(created_at) FROM sales").fetchone()[0][:10]
ym = last[:7]
year = last[:4]
Q = [
 ("dashboard: totals this month", f"SELECT sum(total_amount),sum(total_cost),sum(total_profit),count(*) FROM sales WHERE is_reversed=0 AND created_at>='{ym}-01' AND created_at<='{last} 23:59:59'", True),
 ("report: monthly profit (one month)", f"SELECT sum(total_amount),sum(total_cost) FROM sales WHERE is_reversed=0 AND created_at BETWEEN '{ym}-01 00:00:00' AND '{ym}-28 23:59:59'", True),
 ("report: cash flow by month (whole year)", f"SELECT substr(created_at,1,7),sum(total_amount),sum(total_cost) FROM sales WHERE is_reversed=0 AND created_at BETWEEN '{year}-01-01 00:00:00' AND '{year}-12-31 23:59:59' GROUP BY 1", True),
 ("report: daily trend (last 30 days)", f"SELECT substr(created_at,1,10),sum(total_profit) FROM sales WHERE is_reversed=0 AND created_at>=date('{last}','-30 day') GROUP BY 1", True),
 ("report: product performance (one month)", f"SELECT si.item_id,si.item_name,sum(si.quantity),sum(si.line_total),sum(si.line_cost) FROM sale_items si JOIN sales s ON s.id=si.sale_id WHERE s.is_reversed=0 AND s.created_at BETWEEN '{ym}-01 00:00:00' AND '{ym}-28 23:59:59' GROUP BY si.item_id", True),
 ("report: product performance (whole year)", f"SELECT si.item_id,si.item_name,sum(si.quantity),sum(si.line_total),sum(si.line_cost) FROM sale_items si JOIN sales s ON s.id=si.sale_id WHERE s.is_reversed=0 GROUP BY si.item_id", False),
 ("report: sales mix (whole year)", "SELECT si.item_type,sum(si.line_total) FROM sale_items si JOIN sales s ON s.id=si.sale_id WHERE s.is_reversed=0 GROUP BY 1", False),
 ("sales list: newest 100", "SELECT * FROM sales ORDER BY created_at DESC LIMIT 100", True),
 ("sales list: one waiter, newest 100", "SELECT * FROM sales WHERE waiter_id=2 ORDER BY created_at DESC LIMIT 100", False),
 ("waiter receivables (unsettled)", "SELECT waiter_id,sum(total_amount),count(*) FROM sales WHERE is_settled=0 AND is_reversed=0 GROUP BY waiter_id", False),
 ("one sale's lines", "SELECT * FROM sale_items WHERE sale_id=40000", True),
 ("expenses + purchases, one month", f"SELECT (SELECT sum(amount) FROM expenses WHERE expense_date BETWEEN '{ym}-01' AND '{ym}-31 23:59:59'),(SELECT sum(total_cost) FROM raw_material_purchases WHERE purchase_date BETWEEN '{ym}-01' AND '{ym}-31 23:59:59')", True),
]
bad = []
print(f"{'query':44} {'median ms':>10} {'max ms':>9}  plan")
for name, sql, must_index in Q:
    plan = " | ".join(r[3] for r in db.execute("EXPLAIN QUERY PLAN " + sql))
    ts = []
    for _ in range(a.runs):
        t = time.perf_counter(); db.execute(sql).fetchall(); ts.append((time.perf_counter() - t) * 1000)
    med = statistics.median(ts)
    scan = any(s.startswith("SCAN") and ("sales" in s or "sale_items" in s) and "USING" not in s for s in plan.split(" | "))
    flag = ""
    if med > a.budget_ms: flag += " OVER-BUDGET"; bad.append(name)
    if scan and must_index: flag += " FULL-SCAN"; bad.append(name + " (scan)")
    print(f"{name:44} {med:10.1f} {max(ts):9.1f}  {plan[:70]}{flag}")
print("\nIndicative dev-machine numbers; a low-end PC is typically 3-6x slower: keep the budget low here.")
if bad:
    print("PROBLEMS: " + "; ".join(bad)); raise SystemExit(1)
print("all queries within budget and indexed where a date range is used")
