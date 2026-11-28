import type { Catalog, Category, Deal, DealInput, DeleteOutcome, Item, ItemInput, ItemQuery, ImportSummary } from "../types";
import { call } from "./tauriClient";

export function getItems(query: ItemQuery = {}): Promise<Item[]> {
  return call<Item[]>("inventory_get_items", { query });
}

/** Every sellable item, for resolving a held or parked cart. Unlike `getItems({})`
 * it keeps active items in an archived category — outside items live there. */
export async function getCartItems(): Promise<Item[]> {
  return (await getItems({ includeInactive: true })).filter((item) => item.isActive);
}

/** Every deal with what it contains. Removing one is `deleteItem`. */
export function listDeals(includeInactive = false): Promise<Deal[]> {
  return call<Deal[]>("deals_list", { includeInactive });
}

/** Creates (`id` null) or replaces a deal and its contents. */
export function saveDeal(id: number | null, input: DealInput): Promise<Deal> {
  return call<Deal>("deals_save", { id, input });
}

export function addItem(input: ItemInput): Promise<Item> {
  return call<Item>("inventory_add_item", { input });
}

export function updateItem(id: number, input: ItemInput): Promise<Item> {
  return call<Item>("inventory_update_item", { id, input });
}

/** Deletes outright unless the item has sale history, in which case it is archived. */
export function deleteItem(id: number): Promise<DeleteOutcome> {
  return call<DeleteOutcome>("inventory_delete_item", { id });
}

/** The next unused short code, for the "Add item" form to pre-fill — an
 * Owner/Admin can still type over it. `null` once even a 4-digit code space
 * is exhausted (see the Rust side's `items::suggest_next_short_code`). */
export function suggestShortCode(): Promise<string | null> {
  return call<string | null>("inventory_suggest_short_code", {});
}

export function getCatalog(): Promise<Catalog> {
  return call<Catalog>("inventory_get_catalog", {});
}

export function setItemCatalog(
  id: number,
  subCategoryId: number | null,
  manufacturerId: number | null,
  locationId: number | null,
): Promise<void> {
  return call<void>("inventory_set_item_catalog", { id, subCategoryId, manufacturerId, locationId });
}

export function getCategories(): Promise<Category[]> {
  return call<Category[]>("inventory_get_categories", {});
}

export function addCategory(name: string, imagePath: string | null = null, isTopping = false): Promise<Category> {
  return call<Category>("inventory_add_category", { name, imagePath, isTopping });
}

export function updateCategory(id: number, name: string, imagePath: string | null, isTopping: boolean): Promise<Category> {
  return call<Category>("inventory_update_category", { id, name, imagePath, isTopping });
}

/** Its items stay, uncategorised. */
export function deleteCategory(id: number): Promise<void> {
  return call<void>("inventory_delete_category", { id });
}

/**
 * Uploads a product photo. `dataBase64` is the raw base64 payload (no
 * `data:...;base64,` prefix — strip that client-side first) and `extension`
 * is the file extension without a dot (`"png"`, `"jpg"`, …). Returns the
 * filename to store as `ItemInput.imagePath`.
 */
export function uploadItemImage(dataBase64: string, extension: string): Promise<string> {
  return call<string>("inventory_upload_image", { dataBase64, extension });
}

/** Reads a stored image back as a `data:` URL, ready for an `<img src>`. */
export function getItemImage(fileName: string): Promise<string> {
  return call<string>("inventory_get_image", { fileName });
}

/** Bulk-loads a stock list from a CSV file's raw text content. Imports what
 * it can and reports the rest — see `ImportSummary`. */
export function importItemsCsv(csvContent: string): Promise<ImportSummary> {
  return call<ImportSummary>("inventory_import_csv", { csvContent });
}

/** A ready-to-download example CSV, so a shop owner knows the expected
 * columns before building their own file. */
export function getCsvTemplate(): Promise<string> {
  return call<string>("inventory_csv_template", {});
}

/** Item ids currently qualifying as a "best seller" — ranked by quantity
 * sold in the last `periodDays`, capped at `limit`. Recomputed fresh on every
 * call (never stored), so the fire badge can never go stale; a shop with too
 * little sales history to clear the minimum-quantity floor gets an empty
 * list rather than an arbitrary one. */
export function getBestSellingItemIds(periodDays: number, limit: number): Promise<number[]> {
  return call<number[]>("inventory_get_best_selling_item_ids", { periodDays, limit });
}
