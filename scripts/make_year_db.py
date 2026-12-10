#!/usr/bin/env python3
"""P5-14: build a deterministic YEAR of trading at the OLD (001-016) schema, for speed checks.

  python3 scripts/make_year_db.py [out.db] [--days 365] [--per-day 150] [--end 2026-12-08] [--seed N]

Default: 365 days x 150 sales (about 55,000 sales, 137,000 lines, 40 items, 5 waiters, 12 months of purchases and
expenses; no closed months, so nothing is guarded). Like scripts/make_sample_db.py the file is meant to be MIGRATED BY
THE APP: copy it to the app data dir as the database file and start the app (the first start runs 017+, i.e. the UUID
and integer-money conversions, which is itself a timing worth noting). Never commit the output (*.db is git-ignored).
Then follow docs/PERFORMANCE.md.
"""
import argparse, datetime as dt, glob, os, random, sqlite3, time

ap = argparse.ArgumentParser()
ap.add_argument("out", nargs="?", default="year.db")
ap.add_argument("--days", type=int, default=365)
ap.add_argument("--per-day", type=int, default=150)
ap.add_argument("--end", default="2026-12-08")
ap.add_argument("--seed", type=int, default=20261210)
a = ap.parse_args()
t0 = time.time()
root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
if os.path.exists(a.out):
    os.remove(a.out)
db = sqlite3.connect(a.out)
db.execute("PRAGMA foreign_keys = ON")
db.execute("CREATE TABLE IF NOT EXISTS schema_migrations (filename TEXT PRIMARY KEY, "
           "applied_at TEXT NOT NULL DEFAULT (datetime('now')))")
for f in sorted(glob.glob(os.path.join(root, "migrations", "0[01][0-9]_*.sql"))):
    if int(os.path.basename(f)[:3]) <= 16:
        db.executescript(open(f, encoding="utf-8").read())
        db.execute("INSERT OR IGNORE INTO schema_migrations(filename) VALUES(?)", (os.path.basename(f),))
db.execute("PRAGMA foreign_keys = ON")
r = random.Random(a.seed)

db.execute("UPDATE settings SET is_initialized=1, restaurant_name='Year Test Grill', currency='ETB' WHERE id=1")
db.execute("INSERT INTO users(username,password_hash,full_name,role) VALUES('admin','x','Admin','admin')")
for i, n in enumerate(["Abel", "Bethel", "Chaltu", "Dawit", "Eden"], 1):
    db.execute("INSERT INTO waiters(full_name,phone) VALUES(?,?)", (n, f"09000000{i:02d}"))
for c in ["Drinks", "Mains", "Desserts"]:
    db.execute("INSERT INTO categories(name) VALUES(?)", (c,))
items = []
for i in range(1, 41):
    cat = 1 + (i % 3)
    if cat == 1:
        cost = round(r.uniform(5, 40), 2); price = round(cost * r.uniform(1.4, 2.2), 2)
        db.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES(?,?,?,?,?)",
                   (cat, f"Item {i}", "ready_made", cost, price))
        items.append((i, f"Item {i}", "ready_made", price, cost))
    else:
        price = round(r.uniform(40, 300), 2)
        db.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES(?,?,?,NULL,?)",
                   (cat, f"Item {i}", "cookable", price))
        items.append((i, f"Item {i}", "cookable", price, None))

end = dt.date.fromisoformat(a.end)
days = [end - dt.timedelta(days=d) for d in range(a.days - 1, -1, -1)]
sale_id = 0
sales_rows, line_rows = [], []
for day in days:
    for _ in range(a.per_day):
        sale_id += 1
        ts = f"{day.isoformat()} {r.randint(6, 21):02d}:{r.randint(0, 59):02d}:{r.randint(0, 59):02d}"
        lines = r.sample(items, r.randint(1, 4))
        tq = ta = tc = 0
        for (iid, nm, ty, price, cost) in lines:
            q = r.randint(1, 5)
            lt = round(q * price, 2); lc = round(q * cost, 2) if cost is not None else 0
            tq += q; ta += lt; tc += lc
            line_rows.append((sale_id, iid, nm, ty, q, price, cost, lt, lc, ts))
        old = (end - day).days > 30           # older sales are mostly settled, like real life
        settled = 1 if r.random() < (0.97 if old else 0.4) else 0
        rev = 1 if sale_id % 211 == 0 else 0
        sales_rows.append((1 + sale_id % 5, 1, tq, round(ta, 2), round(tc, 2), round(ta - tc, 2),
                           r.choice(["cash", "card", "other"]), settled, ts if settled else None, ts, rev, ts if rev else None))
with db:
    db.executemany("INSERT INTO sales(waiter_id,user_id,total_quantity,total_amount,total_cost,total_profit,payment_method,"
                   "is_settled,settled_at,created_at,is_reversed,reversed_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)", sales_rows)
    db.executemany("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,unit_cost,"
                   "line_total,line_cost,created_at) VALUES(?,?,?,?,?,?,?,?,?,?)", line_rows)
    for n, u in [("Beef", "kg"), ("Chicken", "kg"), ("Cooking oil", "liter"), ("Flour", "kg")]:
        db.execute("INSERT INTO raw_materials(name,unit) VALUES(?,?)", (n, u))
    months = sorted({d.strftime("%Y-%m") for d in days})
    for m in months:
        for mid in range(1, 5):
            for _ in range(4):
                q = round(r.uniform(5, 60), 2); uc = round(r.uniform(20, 400), 2)
                db.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,supplier,purchase_date)"
                           " VALUES(?,?,?,?,?,?)", (mid, q, uc, round(q * uc, 2), f"Supplier {mid}", f"{m}-{r.randint(1, 28):02d} 09:00:00"))
        for cat in ["Rent", "Utilities", "Salaries", "Maintenance"]:
            db.execute("INSERT INTO expenses(category,description,amount,expense_date) VALUES(?,?,?,?)",
                       (cat, f"{cat} {m}", round(r.uniform(500, 9000), 2), f"{m}-{r.randint(1, 28):02d} 12:00:00"))
assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
db.close()
print(f"wrote {a.out}: {len(sales_rows)} sales, {len(line_rows)} lines, {os.path.getsize(a.out)/1e6:.1f} MB, {time.time()-t0:.1f} s")
