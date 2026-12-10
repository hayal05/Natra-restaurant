#!/usr/bin/env python3
"""P0-09: build a deterministic sample NATRA database at the OLD (001-016) schema.

Contents: 5 waiters, 3 categories, 20 items, 200 sales with lines (a few
reversed, ~40% settled), 4 raw materials with purchases, 2 closed months,
expenses.  Usage:  python3 scripts/make_sample_db.py [out.db]
The output is meant to be migrated by the app (copy it to the app data dir and
start the app) and then compared with scripts/fingerprint.py (see docs/BASELINE.md).
"""
import random, sqlite3, sys, glob, os

out = sys.argv[1] if len(sys.argv) > 1 else "sample.db"
root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
if os.path.exists(out):
    os.remove(out)
db = sqlite3.connect(out)
db.execute("PRAGMA foreign_keys = ON")
# Same bookkeeping table the app uses, so the app sees 001-016 as ALREADY applied
# and runs only 017+ (otherwise it would re-run 006... and fail on duplicate columns).
db.execute("CREATE TABLE IF NOT EXISTS schema_migrations (filename TEXT PRIMARY KEY, "
           "applied_at TEXT NOT NULL DEFAULT (datetime('now')))")
for f in sorted(glob.glob(os.path.join(root, "migrations", "0[01][0-9]_*.sql"))):
    if int(os.path.basename(f)[:3]) <= 16:
        db.executescript(open(f, encoding="utf-8").read())
        db.execute("INSERT OR IGNORE INTO schema_migrations(filename) VALUES(?)", (os.path.basename(f),))
db.execute("PRAGMA foreign_keys = ON")
r = random.Random(20261208)

db.execute("UPDATE settings SET is_initialized=1, restaurant_name='Sample Grill', currency='ETB' WHERE id=1")
db.execute("INSERT INTO users(username,password_hash,full_name,role) VALUES('admin','x','Admin','admin')")
for i, n in enumerate(["Abel", "Bethel", "Chaltu", "Dawit", "Eden"], 1):
    db.execute("INSERT INTO waiters(full_name,phone) VALUES(?,?)", (n, f"09000000{i:02d}"))
for c in ["Drinks", "Mains", "Desserts"]:
    db.execute("INSERT INTO categories(name) VALUES(?)", (c,))
items = []
for i in range(1, 21):
    cat = 1 + (i % 3)
    if cat == 1:   # drinks are ready-made
        cost = round(r.uniform(5, 40), 2); price = round(cost * r.uniform(1.4, 2.2), 2)
        db.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES(?,?,?,?,?)",
                   (cat, f"Item {i}", "ready_made", cost, price))
        items.append((i, f"Item {i}", "ready_made", price, cost))
    else:
        price = round(r.uniform(40, 300), 2)
        db.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES(?,?,?,NULL,?)",
                   (cat, f"Item {i}", "cookable", price))
        items.append((i, f"Item {i}", "cookable", price, None))

months = ["2026-08", "2026-09", "2026-10", "2026-11"]
for s in range(200):
    m = months[s * 4 // 200]
    ts = f"{m}-{r.randint(1, 28):02d} {r.randint(6, 20):02d}:{r.randint(0, 59):02d}:00"
    lines = r.sample(items, r.randint(1, 4))
    tq = ta = tc = 0
    rows = []
    for (iid, nm, ty, price, cost) in lines:
        q = r.randint(1, 5)
        lt = round(q * price, 2); lc = round(q * cost, 2) if cost is not None else 0
        tq += q; ta += lt; tc += lc
        rows.append((iid, nm, ty, q, price, cost, lt, lc, ts))
    settled = 1 if r.random() < 0.4 else 0
    reversed_ = 1 if s % 37 == 0 else 0
    cur = db.execute(
        "INSERT INTO sales(waiter_id,user_id,total_quantity,total_amount,total_cost,total_profit,payment_method,"
        "is_settled,settled_at,created_at,is_reversed,reversed_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        (1 + s % 5, 1, tq, round(ta, 2), round(tc, 2), round(ta - tc, 2), r.choice(["cash", "card", "other"]),
         settled, ts if settled else None, ts, reversed_, ts if reversed_ else None))
    for row in rows:
        db.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,unit_cost,"
                   "line_total,line_cost,created_at) VALUES(?,?,?,?,?,?,?,?,?,?)", (cur.lastrowid, *row))

mats = [("Beef", "kg"), ("Chicken", "kg"), ("Cooking oil", "liter"), ("Flour", "kg")]
for n, u in mats:
    db.execute("INSERT INTO raw_materials(name,unit) VALUES(?,?)", (n, u))
for m in months:
    for mid in range(1, 5):
        q = round(r.uniform(5, 60), 2); uc = round(r.uniform(20, 400), 2)
        db.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,supplier,purchase_date)"
                   " VALUES(?,?,?,?,?,?)", (mid, q, uc, round(q * uc, 2), f"Supplier {mid}", f"{m}-{r.randint(1, 28):02d} 09:00:00"))
for m in months:
    for cat in ["Rent", "Utilities", "Salaries", "Maintenance"]:
        db.execute("INSERT INTO expenses(category,description,amount,expense_date) VALUES(?,?,?,?)",
                   (cat, f"{cat} {m}", round(r.uniform(500, 9000), 2), f"{m}-{r.randint(1, 28):02d} 12:00:00"))

# two closed months (done last: the 012/013 guard triggers block edits afterwards)
for cid, m in enumerate(months[:2], 1):
    db.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES(?, 'closed', ?)",
               (f"{m}-01", f"{m}-28 23:00:00") if False else (f"{m}-01", "2026-12-01 00:00:00"))
    for mid in range(1, 5):
        pq, pv = db.execute("SELECT sum(quantity), sum(total_cost) FROM raw_material_purchases "
                            "WHERE raw_material_id=? AND substr(purchase_date,1,7)=?", (mid, m)).fetchone()
        rem = round(pq * 0.25, 2)
        db.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,opening_quantity,opening_value,"
                   "purchased_quantity,purchased_value,remaining_quantity,closing_value) VALUES(?,?,0,0,?,?,?,?)",
                   (cid, mid, pq, pv, rem, round(pv * 0.25, 2)))
db.commit()
db.execute("PRAGMA integrity_check")
db.close()
print("wrote", out)
