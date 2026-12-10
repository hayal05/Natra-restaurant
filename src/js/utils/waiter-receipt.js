/**
 * Single-sale waiter receipt, rendered from committed checkout snapshots.
 * Print uses an isolated iframe so POS styling doesn't appear on paper.
 */
import { formatNumber } from "./currency.js";
import { escapeHtml } from "./html.js";

// Minor units -> "1,234.50" (integer text only, no float division).
// The receipt iframe (srcdoc) inherits the app CSP (style-src 'self'), so its styles live in a file, not an inline <style>.
export const RECEIPT_CSS_URL = new URL("../../css/waiter-receipt.css", import.meta.url).href;

const amount = (minor) => formatNumber(minor).replace(/^(-?\d+)/, (whole) => whole.replace(/\B(?=(\d{3})+$)/g, ","));

/**
 * Short human-readable reference for a UUID id. Uses the LAST 8 hex digits:
 * in a UUIDv7 the leading digits are the timestamp (equal for sales made
 * within the same minute), the trailing ones are random.
 */
export function shortRef(id) {
  return String(id ?? "").replace(/-/g, "").slice(-8).toUpperCase();
}

export function waiterReceiptHtml({ result, waiterName, cashierName, restaurantName, currency }) {
  const sale = result.sale;
  const items = result.items || [];
  // SQLite stores the sale time in UTC without an offset marker.
  const date = new Date(String(sale.created_at).replace(" ", "T") + "Z");
  const dateLabel = new Intl.DateTimeFormat("en-GB", {
    timeZone: "Africa/Addis_Ababa", day: "2-digit", month: "2-digit", year: "numeric",
  }).format(date);
  const timeLabel = new Intl.DateTimeFormat("en-US", {
    timeZone: "Africa/Addis_Ababa", hour: "2-digit", minute: "2-digit", hour12: true,
  }).format(date);
  const rows = items.map((item) => `<tr>
    <td>${escapeHtml(item.item_name)}</td><td class="num">${item.quantity}</td>
    <td class="num">${amount(item.unit_price)}</td><td class="num">${amount(item.line_total)}</td>
  </tr>`).join("");
  const unit = escapeHtml(currency || "ETB");
  const title = escapeHtml(restaurantName || "Restaurant");
  const total = amount(sale.total_amount);
  return `<!doctype html><html><head><meta charset="utf-8"/><title>Waiter Receipt #${shortRef(sale.id)}</title>
  <link rel="stylesheet" href="${escapeHtml(RECEIPT_CSS_URL)}"/></head><body><main class="paper">
    <div class="app">Natra Restaurant POS</div>
    <div class="restaurant">${title}</div>
    <div class="title">Waiter Outstanding Receipt</div>
    <div class="rule"></div>
    <div class="meta"><span>Transaction Ref</span><span>S-${shortRef(sale.id)}</span></div>
    <div class="meta"><span>Date</span><span>${dateLabel}</span></div>
    <div class="meta"><span>Time</span><span>${timeLabel}</span></div>
    <div class="meta"><span>Waiter</span><span>${escapeHtml(waiterName)}</span></div>
    <div class="meta"><span>Waiter ID</span><span>${escapeHtml(shortRef(sale.waiter_id))}</span></div>
    <div class="meta"><span>Cashier</span><span>${escapeHtml(cashierName || "—")}</span></div>
    <div class="rule"></div>
    <strong>TRANSACTION ITEMS</strong>
    <table><thead><tr><th>Item</th><th class="num">Qty</th><th class="num">Unit</th><th class="num">Subtotal</th></tr></thead><tbody>${rows}</tbody></table>
    <div class="total"><span>Grand total</span><strong>${unit} ${total}</strong></div>
    <div class="total"><span>Amount settled</span><span>${unit} ${amount(0)}</span></div>
    <div class="total due"><span>Outstanding</span><span>${unit} ${total}</span></div>
    <div class="rule"></div>
    <div class="small">Outstanding amount for this transaction only. This receipt is not a payment confirmation.</div>
    <div class="signatures"><div>Waiter Signature</div><div>Authorized By</div></div>
    <footer>Thank you</footer>
  </main></body></html>`;
}

export function printWaiterReceipt(html) {
  const frame = document.createElement("iframe");
  frame.style.cssText = "position:fixed;width:0;height:0;border:0;opacity:0";
  frame.setAttribute("title", "Waiter receipt print");
  document.body.appendChild(frame);
  frame.onload = () => {
    try { frame.contentWindow.focus(); frame.contentWindow.print(); }
    catch (err) { frame.remove(); throw err; }
  };
  frame.srcdoc = html;
  // Keep frame during the print dialog; clean it up after the dialog closes.
  frame.contentWindow?.addEventListener("afterprint", () => frame.remove(), { once:true });
}
