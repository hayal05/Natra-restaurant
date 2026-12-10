#!/usr/bin/env python3
"""P0-10 / P1-51 / P1-52: fingerprint of a NATRA database (works before AND after the
UUID/money migrations) + PRAGMA checks.

  python3 scripts/fingerprint.py DB [--scale N] [--out file.json]   # print / save
  python3 scripts/fingerprint.py DB --compare sample_fingerprint.json [--scale N]

--scale N: divide money columns by N (use 100 once money is stored as minor units
(P1-54+); 1 while money is still REAL). Compare uses cent-rounded numbers.
Exit code 0 = identical and checks clean, 1 = otherwise.
"""
import argparse, json, sqlite3, sys

ap = argparse.ArgumentParser()
ap.add_argument("db"); ap.add_argument("--scale", type=float, default=1.0)
ap.add_argument("--out"); ap.add_argument("--compare")
a = ap.parse_args()
db = sqlite3.connect(f"file:{a.db}?mode=ro", uri=True)

def cols(t):
    return {r[1] for r in db.execute(f"PRAGMA table_info({t})")}
def live(t, alias=""):
    p = alias + "." if alias else ""
    return f" AND {p}deleted_at IS NULL" if "deleted_at" in cols(t) else ""
def m(x):
    return round((x or 0) / a.scale, 2)

fp = {}
fp["counts"] = {t: db.execute(f"SELECT count(*) FROM {t} WHERE 1=1{live(t)}").fetchone()[0]
                for t in ["waiters", "categories", "items", "sales", "sale_items", "raw_materials",
                          "raw_material_purchases", "expenses", "raw_material_month_closings",
                          "raw_material_month_closing_lines", "raw_material_closing_audit"]}
tot = db.execute(f"SELECT sum(total_amount),sum(total_cost),sum(total_profit),sum(total_quantity) FROM sales "
                 f"WHERE is_reversed=0{live('sales')}").fetchone()
fp["sales_totals"] = {"amount": m(tot[0]), "cost": m(tot[1]), "profit": m(tot[2]), "qty": tot[3]}
fp["reversed_sales"] = db.execute(f"SELECT count(*) FROM sales WHERE is_reversed=1{live('sales')}").fetchone()[0]
fp["sale_lines_total"] = m(db.execute(f"SELECT sum(line_total) FROM sale_items WHERE 1=1{live('sale_items')}").fetchone()[0])
fp["sales_by_month"] = {k: [m(x), m(c), m(p)] for k, x, c, p in db.execute(
    f"SELECT substr(created_at,1,7),sum(total_amount),sum(total_cost),sum(total_profit) FROM sales "
    f"WHERE is_reversed=0{live('sales')} GROUP BY 1 ORDER BY 1")}
fp["purchases_by_month"] = {k: m(v) for k, v in db.execute(
    f"SELECT substr(purchase_date,1,7),sum(total_cost) FROM raw_material_purchases WHERE 1=1{live('raw_material_purchases')} GROUP BY 1 ORDER BY 1")}
fp["purchases_by_material"] = {k: [round(q, 2), m(v)] for k, q, v in db.execute(
    f"SELECT rm.name,sum(p.quantity),sum(p.total_cost) FROM raw_material_purchases p JOIN raw_materials rm ON rm.id=p.raw_material_id "
    f"WHERE 1=1{live('raw_material_purchases','p')} GROUP BY rm.name ORDER BY rm.name")}
fp["expenses_by_month"] = {k: m(v) for k, v in db.execute(
    f"SELECT substr(expense_date,1,7),sum(amount) FROM expenses WHERE 1=1{live('expenses')} GROUP BY 1 ORDER BY 1")}
fp["receivables_by_waiter"] = {k: m(v) for k, v in db.execute(
    f"SELECT w.full_name,coalesce(sum(s.total_amount),0) FROM waiters w LEFT JOIN sales s ON s.waiter_id=w.id "
    f"AND s.is_settled=0 AND s.is_reversed=0{live('sales','s')} GROUP BY w.full_name ORDER BY w.full_name")}
fp["items_prices"] = {k: [m(p), m(c) if c is not None else None] for k, p, c in db.execute(
    f"SELECT name,selling_price,purchase_cost FROM items WHERE 1=1{live('items')} ORDER BY name")}
fp["closings"] = {k: [s, m(pv), m(cv)] for k, s, pv, cv in db.execute(
    "SELECT c.period_month,c.status,sum(l.purchased_value),sum(l.closing_value) FROM raw_material_month_closings c "
    "JOIN raw_material_month_closing_lines l ON l.closing_id=c.id GROUP BY c.period_month ORDER BY 1")}
profit_by_month = {}
for k, v in fp["sales_by_month"].items():
    profit_by_month[k] = round(v[2] - fp["expenses_by_month"].get(k, 0) - fp["purchases_by_month"].get(k, 0), 2)
fp["profit_after_expenses_and_purchases_by_month"] = profit_by_month

checks = {"foreign_key_check": [list(r) for r in db.execute("PRAGMA foreign_key_check")],
          "integrity_check": [r[0] for r in db.execute("PRAGMA integrity_check")]}
ok_checks = checks["foreign_key_check"] == [] and checks["integrity_check"] == ["ok"]
print("P1-52 PRAGMA foreign_key_check:", "clean" if not checks["foreign_key_check"] else checks["foreign_key_check"][:5])
print("P1-52 PRAGMA integrity_check:", checks["integrity_check"])

text = json.dumps(fp, indent=1, sort_keys=True)
if a.out:
    open(a.out, "w").write(text + "\n"); print("wrote", a.out)
if a.compare:
    want = json.load(open(a.compare))
    bad = [k for k in sorted(set(want) | set(fp)) if json.loads(text).get(k) != want.get(k)]
    for k in bad:
        print("MISMATCH", k, "\n  expected:", json.dumps(want.get(k))[:300], "\n  got:     ", json.dumps(fp.get(k))[:300])
    print("P1-51 fingerprint:", "IDENTICAL" if not bad else f"{len(bad)} section(s) differ")
    sys.exit(0 if (not bad and ok_checks) else 1)
if not a.out:
    print(text)
sys.exit(0 if ok_checks else 1)
