//! Builds the daily backup workbook.
//!
//! Deliberately a full dump of every table, not an aggregated report —
//! the point of a backup is that the business's data can be
//! reconstructed from it, so each sheet mirrors a table's columns
//! 1:1 rather than summarizing. `reports::` (see `services::report_service`)
//! is for the "what happened" views; this is for "what do we have".

use rusqlite::Connection;
use rust_xlsxwriter::{Format, Workbook, Worksheet};

use crate::errors::AppResult;
use crate::models::category::Category;
use crate::models::{Expense, Item, RawMaterial, RawMaterialPurchase, Sale, SaleItem, Waiter};
use crate::money::{self, Minor};

/// How money is written: the database holds integer minor units, the
/// workbook shows the same amounts the app shows (major units with the
/// currency's decimals), as real numbers so Excel can still add them.
struct MoneyOut {
    scale: i64,
    fmt: Format,
}

impl MoneyOut {
    fn new(conn: &Connection) -> AppResult<Self> {
        let scale = money::currency_scale(conn)?;
        Ok(MoneyOut { scale, fmt: Format::new().set_num_format(money::excel_format(scale)) })
    }
    fn major(&self, minor: Minor) -> f64 {
        money::from_minor_with_scale(minor, self.scale)
    }
}

/// Query every business table and return the finished .xlsx file as
/// bytes, ready to write to disk. Runs entirely against the given
/// connection — the caller (backup::manager) owns locking it.
pub fn build_workbook(conn: &Connection) -> AppResult<Vec<u8>> {
    let mut workbook = Workbook::new();
    let header = header_format();
    let money = MoneyOut::new(conn)?;

    write_sales(&mut workbook, conn, &header, &money)?;
    write_sale_items(&mut workbook, conn, &header, &money)?;
    write_expenses(&mut workbook, conn, &header, &money)?;
    write_raw_material_purchases(&mut workbook, conn, &header, &money)?;
    write_raw_materials(&mut workbook, conn, &header)?;
    write_items(&mut workbook, conn, &header, &money)?;
    write_categories(&mut workbook, conn, &header)?;
    write_waiters(&mut workbook, conn, &header)?;

    Ok(workbook.save_to_buffer()?)
}

fn header_format() -> Format {
    Format::new().set_bold().set_background_color("#EFEAE3")
}

/// Writes a header row, auto-fits columns, and returns the sheet ready
/// for data rows starting at row 1.
fn new_sheet<'a>(workbook: &'a mut Workbook, name: &str, headers: &[&str], header_fmt: &Format) -> AppResult<&'a mut Worksheet> {
    let sheet = workbook.add_worksheet();
    sheet.set_name(name)?;
    for (col, title) in headers.iter().enumerate() {
        sheet.write_with_format(0, col as u16, *title, header_fmt)?;
    }
    Ok(sheet)
}

fn opt_str(v: &Option<String>) -> &str {
    v.as_deref().unwrap_or("")
}

fn write_sales(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format, money: &MoneyOut) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM sales ORDER BY id")?;
    let rows: Vec<Sale> = stmt.query_map([], Sale::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Sales",
        &[
            "ID", "Waiter ID", "User ID", "Total Qty", "Total Amount", "Total Cost",
            "Total Profit", "Payment Method", "Settled", "Settled At", "Note", "Created At", "Updated At",
        ],
        header_fmt,
    )?;

    for (i, s) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, s.id.as_str())?;
        sheet.write(r, 1, s.waiter_id.as_str())?;
        sheet.write(r, 2, s.user_id.as_deref().unwrap_or_default())?;
        sheet.write(r, 3, s.total_quantity)?;
        sheet.write_with_format(r, 4, money.major(s.total_amount), &money.fmt)?;
        sheet.write_with_format(r, 5, money.major(s.total_cost), &money.fmt)?;
        sheet.write_with_format(r, 6, money.major(s.total_profit), &money.fmt)?;
        sheet.write(r, 7, s.payment_method.as_str())?;
        sheet.write_boolean(r, 8, s.is_settled)?;
        sheet.write(r, 9, opt_str(&s.settled_at))?;
        sheet.write(r, 10, opt_str(&s.note))?;
        sheet.write(r, 11, s.created_at.as_str())?;
        sheet.write(r, 12, s.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_sale_items(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format, money: &MoneyOut) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM sale_items ORDER BY id")?;
    let rows: Vec<SaleItem> = stmt.query_map([], SaleItem::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Sale Items",
        &[
            "ID", "Sale ID", "Item ID", "Item Name", "Item Type", "Quantity",
            "Unit Price", "Unit Cost", "Line Total", "Line Cost", "Created At",
        ],
        header_fmt,
    )?;

    for (i, si) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, si.id.as_str())?;
        sheet.write(r, 1, si.sale_id.as_str())?;
        sheet.write(r, 2, si.item_id.as_str())?;
        sheet.write(r, 3, si.item_name.as_str())?;
        sheet.write(r, 4, si.item_type.as_str())?;
        sheet.write(r, 5, si.quantity)?;
        sheet.write_with_format(r, 6, money.major(si.unit_price), &money.fmt)?;
        sheet.write_with_format(r, 7, money.major(si.unit_cost.unwrap_or_default()), &money.fmt)?;
        sheet.write_with_format(r, 8, money.major(si.line_total), &money.fmt)?;
        sheet.write_with_format(r, 9, money.major(si.line_cost), &money.fmt)?;
        sheet.write(r, 10, si.created_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_expenses(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format, money: &MoneyOut) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM expenses WHERE deleted_at IS NULL ORDER BY id")?;
    let rows: Vec<Expense> = stmt.query_map([], Expense::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Expenses",
        &["ID", "Category", "Description", "Amount", "Expense Date", "Note", "Created At", "Updated At"],
        header_fmt,
    )?;

    for (i, e) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, e.id.as_str())?;
        sheet.write(r, 1, e.category.as_str())?;
        sheet.write(r, 2, opt_str(&e.description))?;
        sheet.write_with_format(r, 3, money.major(e.amount), &money.fmt)?;
        sheet.write(r, 4, e.expense_date.as_str())?;
        sheet.write(r, 5, opt_str(&e.note))?;
        sheet.write(r, 6, e.created_at.as_str())?;
        sheet.write(r, 7, e.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_raw_material_purchases(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format, money: &MoneyOut) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM raw_material_purchases WHERE deleted_at IS NULL ORDER BY created_at, id")?;
    let rows: Vec<RawMaterialPurchase> = stmt.query_map([], RawMaterialPurchase::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Raw Material Purchases",
        &[
            "ID", "Raw Material ID", "Quantity", "Unit Cost", "Total Cost",
            "Supplier", "Purchase Date", "Note", "Created At", "Updated At",
        ],
        header_fmt,
    )?;

    for (i, p) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, p.id.as_str())?;
        sheet.write(r, 1, p.raw_material_id.as_str())?;
        sheet.write(r, 2, p.quantity)?;
        sheet.write_with_format(r, 3, money.major(p.unit_cost), &money.fmt)?;
        sheet.write_with_format(r, 4, money.major(p.total_cost), &money.fmt)?;
        sheet.write(r, 5, opt_str(&p.supplier))?;
        sheet.write(r, 6, p.purchase_date.as_str())?;
        sheet.write(r, 7, opt_str(&p.note))?;
        sheet.write(r, 8, p.created_at.as_str())?;
        sheet.write(r, 9, p.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_raw_materials(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM raw_materials WHERE deleted_at IS NULL ORDER BY created_at, name")?;
    let rows: Vec<RawMaterial> = stmt.query_map([], RawMaterial::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Raw Materials",
        &["ID", "Name", "Unit", "Active", "Created At", "Updated At"],
        header_fmt,
    )?;

    for (i, m) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, m.id.as_str())?;
        sheet.write(r, 1, m.name.as_str())?;
        sheet.write(r, 2, m.unit.as_str())?;
        sheet.write_boolean(r, 3, m.is_active)?;
        sheet.write(r, 4, m.created_at.as_str())?;
        sheet.write(r, 5, m.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_items(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format, money: &MoneyOut) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM items WHERE deleted_at IS NULL ORDER BY created_at, name")?;
    let rows: Vec<Item> = stmt.query_map([], Item::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Items",
        &[
            "ID", "Category ID", "Name", "Type", "Purchase Cost", "Selling Price",
            "Active", "Created At", "Updated At",
        ],
        header_fmt,
    )?;

    for (i, it) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, it.id.as_str())?;
        sheet.write(r, 1, it.category_id.as_deref().unwrap_or_default())?;
        sheet.write(r, 2, it.name.as_str())?;
        sheet.write(r, 3, it.item_type.as_str())?;
        sheet.write_with_format(r, 4, money.major(it.purchase_cost.unwrap_or_default()), &money.fmt)?;
        sheet.write_with_format(r, 5, money.major(it.selling_price), &money.fmt)?;
        sheet.write_boolean(r, 6, it.is_active)?;
        sheet.write(r, 7, it.created_at.as_str())?;
        sheet.write(r, 8, it.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_categories(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM categories WHERE deleted_at IS NULL ORDER BY created_at, name")?;
    let rows: Vec<Category> = stmt.query_map([], Category::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Categories",
        &["ID", "Name", "Description", "Created At", "Updated At"],
        header_fmt,
    )?;

    for (i, c) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, c.id.as_str())?;
        sheet.write(r, 1, c.name.as_str())?;
        sheet.write(r, 2, opt_str(&c.description))?;
        sheet.write(r, 3, c.created_at.as_str())?;
        sheet.write(r, 4, c.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

fn write_waiters(workbook: &mut Workbook, conn: &Connection, header_fmt: &Format) -> AppResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM waiters ORDER BY id")?;
    let rows: Vec<Waiter> = stmt.query_map([], Waiter::from_row)?.collect::<Result<_, _>>()?;

    let sheet = new_sheet(
        workbook,
        "Waiters",
        &["ID", "Full Name", "Phone", "Active", "Created At", "Updated At"],
        header_fmt,
    )?;

    for (i, w) in rows.iter().enumerate() {
        let r = (i + 1) as u32;
        sheet.write(r, 0, w.id.as_str())?;
        sheet.write(r, 1, w.full_name.as_str())?;
        sheet.write(r, 2, opt_str(&w.phone))?;
        sheet.write_boolean(r, 3, w.is_active)?;
        sheet.write(r, 4, w.created_at.as_str())?;
        sheet.write(r, 5, w.updated_at.as_str())?;
    }
    sheet.autofit();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn builds_a_workbook_against_an_empty_database() {
        let conn = db();
        let bytes = build_workbook(&conn).unwrap();
        // A real xlsx is a zip archive — "PK" magic bytes at minimum.
        assert!(bytes.len() > 2);
        assert_eq!(&bytes[0..2], b"PK");
    }

    #[test]
    fn builds_a_workbook_with_data() {
        let conn = db();
        conn.execute("INSERT INTO waiters (full_name) VALUES ('Abebe')", []).unwrap();
        conn.execute(
            "INSERT INTO categories (name) VALUES ('Drinks')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO items (name, type, purchase_cost, selling_price) VALUES ('Water', 'ready_made', 100, 200)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO expenses (category, amount) VALUES ('Rent', 10000)",
            [],
        )
        .unwrap();

        let bytes = build_workbook(&conn).unwrap();
        assert!(bytes.len() > 2);
    }

    #[test]
    fn money_cells_show_major_units_like_the_app() {
        use calamine::{Data, Reader, Xlsx};
        let conn = db();
        conn.execute("INSERT INTO waiters (full_name) VALUES ('Abebe')", []).unwrap();
        conn.execute("INSERT INTO items (name, type, purchase_cost, selling_price) VALUES ('Water', 'ready_made', 150, 1999)", []).unwrap();
        conn.execute("INSERT INTO expenses (category, amount) VALUES ('Rent', 123456)", []).unwrap();
        conn.execute(
            "INSERT INTO sales (waiter_id, total_quantity, total_amount, total_cost, total_profit) VALUES ((SELECT id FROM waiters), 1, 1999, 150, 1849)",
            [],
        ).unwrap();
        let bytes = build_workbook(&conn).unwrap();
        let mut book: Xlsx<_> = Xlsx::new(std::io::Cursor::new(bytes)).unwrap();
        let cell = |book: &mut Xlsx<_>, sheet: &str, row: usize, col: usize| -> f64 {
            match book.worksheet_range(sheet).unwrap().get((row, col)).unwrap() {
                Data::Float(f) => *f,
                Data::Int(i) => *i as f64,
                other => panic!("not a number: {other:?}"),
            }
        };
        assert_eq!(cell(&mut book, "Items", 1, 4), 1.5);
        assert_eq!(cell(&mut book, "Items", 1, 5), 19.99);
        assert_eq!(cell(&mut book, "Expenses", 1, 3), 1234.56);
        assert_eq!(cell(&mut book, "Sales", 1, 4), 19.99);
        assert_eq!(cell(&mut book, "Sales", 1, 5), 1.5);
        assert_eq!(cell(&mut book, "Sales", 1, 6), 18.49);
    }
}
