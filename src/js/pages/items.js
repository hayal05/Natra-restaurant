import * as api from "../api.js";
import { store, pushToast, withErrorToast } from "../state.js";
import { renderTable } from "../components/table.js";
import { openModal, closeModal } from "../components/modal.js";
import { formatMoney, formatNumber, parseMoney } from "../utils/currency.js";
import { firstError, isNonEmpty, isNonNegativeNumber } from "../utils/validation.js";
import { escapeHtml, escapeAttr } from "../utils/html.js";

export const title = "Items";
let itemCache = new Map();

const NAVY_BUTTON_STYLE = "background:#0b2a4a;color:#fff;border-color:#0b2a4a;";
const PENCIL_ICON = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/><path d="m15 5 4 4"/></svg>`;

export async function render(container) {
  container.innerHTML = `
    <div class="items-toolbar">
      <div class="items-filter-group">
        <select class="select" id="type-filter" aria-label="Filter item type">
          <option value="">All types</option><option value="ready_made">Ready-made</option><option value="cookable">Cookable</option>
        </select>
        <label class="checkbox-row"><input type="checkbox" id="show-inactive" /> <span>Show inactive</span></label>
      </div>
      <span class="badge badge-neutral" id="item-count">0 records</span>
    </div>
    <div class="items-workspace">
      <section class="card items-pane items-pane-wide">
        <div class="card-header items-menu-header">
          <span class="card-title">Menu items</span>
          <div class="items-header-actions">
            <div class="items-filter-group items-inline-filters">
              <select class="select" id="type-filter-header" aria-label="Filter item type">
                <option value="">All types</option><option value="ready_made">Ready-made</option><option value="cookable">Cookable</option>
              </select>
              <label class="checkbox-row"><input type="checkbox" id="show-inactive-header" /> <span>Show inactive</span></label>
              <span class="badge badge-neutral" id="item-count-header">0 records</span>
            </div>
            <button class="btn btn-sm" style="${NAVY_BUTTON_STYLE}" id="add-item-btn" data-no-header-promotion="true" type="button">Add item</button>
          </div>
        </div>
        <div class="items-pane-scroll" id="item-table"></div>
      </section>
      <section class="card items-pane items-pane-narrow">
        <div class="card-header">
          <span class="card-title">Categories</span>
          <button class="btn btn-sm" style="${NAVY_BUTTON_STYLE}" id="add-category-btn" data-no-header-promotion="true" type="button">Add category</button>
        </div>
        <div class="items-pane-scroll" id="category-table"></div>
      </section>
    </div>`;

  // Keep the old filter elements out of the page flow. The functional controls
  // are now the compact controls in the Menu items title bar.
  const oldToolbar = container.querySelector(".items-toolbar");
  if (oldToolbar) oldToolbar.remove();

  // The router moves this page's DOM out of `container` into the live outlet
  // once render() resolves, leaving `container` itself empty. Every element a
  // later callback (filter change, modal submit, row action) needs must be
  // captured here while `container` still holds it - never re-queried from
  // `container` afterwards.
  const els = {
    typeFilter: container.querySelector("#type-filter-header"),
    showInactive: container.querySelector("#show-inactive-header"),
    itemCount: container.querySelector("#item-count-header"),
    itemTable: container.querySelector("#item-table"),
    categoryTable: container.querySelector("#category-table"),
    addItemBtn: container.querySelector("#add-item-btn"),
    addCategoryBtn: container.querySelector("#add-category-btn"),
  };

  els.typeFilter.addEventListener("change", () => loadItems(els, categories));
  els.showInactive.addEventListener("change", () => loadItems(els, categories));

  let categories = await loadCategories(els);
  els.addItemBtn.addEventListener("click", () => openItemModal(els, categories));
  els.addCategoryBtn.addEventListener("click", () => openCategoryModal(els));
  await loadItems(els, categories);
}

async function loadCategories(els) {
  try { const categories = await withErrorToast(() => api.items.listCategories()); renderCategoryTable(els, categories); return categories; }
  catch { renderCategoryTable(els, []); return []; }
}

function renderCategoryTable(els, categories) {
  renderTable(els.categoryTable, {
    columns: [
      { key: "name", label: "Category" },
      { key: "actions", label: "Action", format: (category) => { const button = document.createElement("button"); button.className = "btn btn-secondary btn-sm"; button.textContent = "Add item"; button.addEventListener("click", () => openItemModal(els, categories, category.id)); return button; } },
    ], rows: categories, emptyMessage: "No categories yet.", getRowKey: (category) => category.id,
  });
}

async function loadItems(els, categories = []) {
  const currency = store.getState().settings?.currency ?? "USD";
  const showInactive = els.showInactive?.checked ?? false;
  const itemType = els.typeFilter?.value || null;
  const categoryMap = new Map(categories.map((c) => [c.id, c.name]));
  let items;
  try {
    // Fetch the complete item set and apply the two UI filters locally as well.
    // This keeps the controls reliable even if an older backend ignores one
    // of the optional filter fields.
    items = await withErrorToast(() => api.items.list({ only_active: false, item_type: null, category_id: null }));
    items.forEach((item) => itemCache.set(item.id, item));
    items = items.filter((item) => showInactive || item.is_active !== false);
    if (itemType) items = items.filter((item) => item.type === itemType || item.item_type === itemType);
  } catch {
    items = Array.from(itemCache.values()).filter((item) => showInactive || item.is_active !== false);
    if (itemType) items = items.filter((item) => item.type === itemType || item.item_type === itemType);
  }
  const countText = `${items.length} record${items.length === 1 ? "" : "s"}`;
  if (els.itemCount) els.itemCount.textContent = countText;
  renderTable(els.itemTable, {
    columns: [
      { key: "name", label: "Item" },
      { key: "type", label: "Type", format: (item) => { const b = document.createElement("span"); const cookable = item.type === "cookable" || item.item_type === "cookable"; b.className = `badge ${cookable ? "badge-navy" : "badge-neutral"}`; b.textContent = cookable ? "Cookable" : "Ready-made"; return b; } },
      { key: "category", label: "Category", format: (item) => categoryMap.get(item.category_id) || "—" },
      { key: "purchase_cost", label: "Unit cost", numeric: true, format: (item) => item.purchase_cost == null ? "Raw materials" : formatMoney(item.purchase_cost, currency) },
      { key: "selling_price", label: "Selling price", numeric: true, format: (item) => formatMoney(item.selling_price, currency) },
      { key: "status", label: "Status", format: (item) => { const b = document.createElement("span"); b.className = `badge ${item.is_active ? "badge-sage" : "badge-neutral"}`; b.textContent = item.is_active ? "Active" : "Inactive"; return b; } },
      { key: "actions", label: "Actions", format: (item) => { const actions = document.createElement("div"); actions.className = "row-actions"; const edit = document.createElement("button"); edit.className = "btn btn-secondary btn-sm btn-icon"; edit.type = "button"; edit.title = "Edit pricing"; edit.setAttribute("aria-label", "Edit pricing"); edit.innerHTML = PENCIL_ICON; edit.addEventListener("click", () => openPricingModal(els, item, categories)); actions.appendChild(edit); const toggle = document.createElement("button"); toggle.className = "btn btn-ghost btn-sm"; toggle.textContent = item.is_active ? "Deactivate" : "Activate"; toggle.addEventListener("click", async () => { try { await withErrorToast(() => api.items.setActive(item.id, !item.is_active)); item.is_active = !item.is_active; itemCache.set(item.id, item); await loadItems(els, categories); } catch {} }); actions.appendChild(toggle); return actions; } },
    ], rows: items, emptyMessage: "No items yet — add your first menu item to start selling.", getRowKey: (item) => item.id,
  });
}

function openCategoryModal(els) {
  const form = document.createElement("form"); form.noValidate = true;
  form.innerHTML = `<div class="field"><label class="field-label" for="category-name">Category name</label><input class="input" id="category-name" name="name" type="text" autofocus /><span class="field-error" id="category-name-error"></span></div><div class="field"><label class="field-label" for="category-description">Description (optional)</label><textarea class="input" id="category-description" name="description" rows="3" style="resize:vertical;"></textarea></div>`;
  const cancel = document.createElement("button"); cancel.className = "btn btn-secondary"; cancel.type = "button"; cancel.textContent = "Cancel"; cancel.addEventListener("click", closeModal);
  const save = document.createElement("button"); save.className = "btn btn-primary"; save.type = "button"; save.textContent = "Create category"; save.addEventListener("click", () => form.requestSubmit());
  openModal({ title: "New category", content: form, actions: [cancel, save] });
  form.addEventListener("submit", async (e) => { e.preventDefault(); const name = form.name.value.trim(); if (!isNonEmpty(name)) { showFieldError(form, "category-name", "Enter a category name."); return; } save.disabled = true; try { await withErrorToast(() => api.items.createCategory(name, form.description.value.trim() || null)); pushToast("Category created.", "success"); closeModal(); const categories = await loadCategories(els); await loadItems(els, categories); } catch { save.disabled = false; } });
}

function openItemModal(els, categories, selectedCategoryId = null) {
  const form = document.createElement("form"); form.noValidate = true;
  form.innerHTML = `<div class="field"><label class="field-label" for="item-name">Name</label><input class="input" id="item-name" name="name" type="text" autofocus /><span class="field-error" id="item-name-error"></span></div><div class="field"><label class="field-label" for="item-category">Category</label><div style="display:flex;gap:.5rem;align-items:center;"><select class="select" id="item-category" name="categoryId" style="flex:1;"><option value="">No category</option></select><button class="btn btn-secondary btn-sm" type="button" id="quick-category">New</button></div></div><div class="field"><label class="field-label">Type</label><div class="checkbox-row" style="gap:var(--space-4);"><label><input type="radio" name="itemType" value="ready_made" checked /> Ready-made</label><label><input type="radio" name="itemType" value="cookable" /> Cookable</label></div></div><div class="field" id="cost-field"><label class="field-label" for="item-cost">Purchase cost</label><input class="input input-mono" id="item-cost" name="purchaseCost" type="number" step="0.01" min="0" /><span class="field-error" id="item-cost-error"></span></div><div class="field"><label class="field-label" for="item-price">Selling price</label><input class="input input-mono" id="item-price" name="sellingPrice" type="number" step="0.01" min="0" /><span class="field-error" id="item-price-error"></span></div>`;
  const categorySelect = form.querySelector("#item-category");
  categories.forEach((c) => {
    const option = document.createElement("option");
    option.value = c.id;
    option.textContent = c.name;
    option.selected = selectedCategoryId === c.id;
    categorySelect.appendChild(option);
  });
  form.querySelector("#quick-category").addEventListener("click", () => openCategoryModal(els));
  const costField = form.querySelector("#cost-field"); const costInput = form.querySelector("#item-cost");
  form.querySelectorAll('input[name="itemType"]').forEach((radio) => radio.addEventListener("change", () => { const cookable = form.itemType.value === "cookable"; costField.style.display = cookable ? "none" : "flex"; if (cookable) costInput.value = ""; }));
  const cancel = document.createElement("button"); cancel.className = "btn btn-secondary"; cancel.type = "button"; cancel.textContent = "Cancel"; cancel.addEventListener("click", closeModal);
  const save = document.createElement("button"); save.className = "btn btn-primary"; save.type = "button"; save.textContent = "Add item"; save.addEventListener("click", () => form.requestSubmit());
  openModal({ title: "New item", content: form, actions: [cancel, save] });
  form.addEventListener("submit", async (e) => { e.preventDefault(); clearFormErrors(form); const name = form.name.value.trim(); const itemType = form.itemType.value; const sellingPrice = parseMoney(form.sellingPrice.value); const purchaseCostRaw = form.purchaseCost.value; const purchaseCost = itemType === "ready_made" ? parseMoney(purchaseCostRaw) : null; /* money is sent as integer minor units (19.99 -> 1999); parseMoney gives null for invalid text */ const error = firstError([[isNonEmpty(name), "Enter an item name."],[isNonNegativeNumber(sellingPrice), "Enter a valid selling price."],[itemType !== "ready_made" || (purchaseCostRaw !== "" && isNonNegativeNumber(purchaseCost)), "Ready-made items need a purchase cost."]]); if (error) { showFieldError(form, error.includes("selling") ? "item-price" : error.includes("cost") ? "item-cost" : "item-name", error); return; } save.disabled = true; try { const created = await withErrorToast(() => api.items.create({ category_id: form.categoryId.value || null, name, item_type: itemType, purchase_cost: purchaseCost, selling_price: sellingPrice })); if (created && created.id != null) itemCache.set(created.id, created); pushToast("Item added.", "success"); closeModal(); const freshCategories = await loadCategories(els); await loadItems(els, freshCategories); } catch { save.disabled = false; } });
}

function openPricingModal(els, item, categories = []) {
  const cookable = item.type === "cookable"; const form = document.createElement("form"); form.noValidate = true;
  form.innerHTML = `<p style="font-size:var(--text-sm);color:var(--color-ink-soft);margin-bottom:var(--space-4);">${escapeHtml(item.name)} — pricing only.</p><div class="field"><label class="field-label" for="edit-price">Selling price</label><input class="input input-mono" id="edit-price" type="number" step="0.01" min="0" value="${escapeAttr(formatNumber(item.selling_price))}" /><span class="field-error" id="edit-price-error"></span></div>${cookable ? "" : `<div class="field"><label class="field-label" for="edit-cost">Purchase cost</label><input class="input input-mono" id="edit-cost" type="number" step="0.01" min="0" value="${escapeAttr(item.purchase_cost == null ? "" : formatNumber(item.purchase_cost))}" /><span class="field-error" id="edit-cost-error"></span></div>`}`;
  const cancel = document.createElement("button"); cancel.className = "btn btn-secondary"; cancel.type = "button"; cancel.textContent = "Cancel"; cancel.addEventListener("click", closeModal);
  const save = document.createElement("button"); save.className = "btn btn-primary"; save.type = "button"; save.textContent = "Save"; save.addEventListener("click", () => form.requestSubmit());
  openModal({ title: "Edit pricing", content: form, actions: [cancel, save] });
  form.addEventListener("submit", async (e) => { e.preventDefault(); const sellingPrice = parseMoney(form.querySelector("#edit-price").value); const purchaseCost = cookable ? null : parseMoney(form.querySelector("#edit-cost").value); if (!isNonNegativeNumber(sellingPrice)) { showFieldError(form, "edit-price", "Enter a valid selling price."); return; } if (!cookable && !isNonNegativeNumber(purchaseCost)) { showFieldError(form, "edit-cost", "Enter a valid purchase cost."); return; } save.disabled = true; try { await withErrorToast(() => api.items.updatePricing(item.id, sellingPrice, purchaseCost)); item.selling_price = sellingPrice; item.purchase_cost = purchaseCost; itemCache.set(item.id, item); pushToast("Pricing updated.", "success"); closeModal(); await loadItems(els, categories); } catch { save.disabled = false; } });
}

function showFieldError(form, fieldId, message) { const input = form.querySelector(`#${fieldId}`); const errorEl = form.querySelector(`#${fieldId}-error`); if (input) input.classList.add("has-error"); if (errorEl) errorEl.textContent = message; }
function clearFormErrors(form) { form.querySelectorAll(".input,.select").forEach((el) => el.classList.remove("has-error")); form.querySelectorAll(".field-error").forEach((el) => (el.textContent = "")); }
