/**
 * Money fields cross IPC as integer minor units (paisa), matching the Rust
 * side and CLAUDE.md's convention — never floats. Components convert to/from
 * a decimal amount only in the add/edit form, at the input boundary.
 */

export interface Category {
  id: number;
  name: string;
  /** Photo filename, shown with `ItemImage` like a product photo. */
  imagePath: string | null;
  /** A topping group: its items are offered as toppings, not on the billing grid. */
  isTopping: boolean;
  /** Off the billing screen, with its items, while the owner has it inactive. */
  isActive: boolean;
}

/** A catalog entry the item form can pick (managed from the web dashboard). */
export interface CatalogEntry {
  id: number;
  name: string;
  categoryId: number | null;
}

export interface Catalog {
  subCategories: CatalogEntry[];
  manufacturers: CatalogEntry[];
  locations: CatalogEntry[];
}

export interface Item {
  id: number;
  name: string;
  barcode: string | null;
  /** Short (2-4 digit) PLU-style code for keyboard-first billing — a cashier
   * types this into the billing screen's quick-entry buffer instead of
   * scanning. `null` for most items until an Owner/Admin sets one; such an
   * item just stays reachable only via search/tap/barcode, as before. */
  shortCode: string | null;
  /** Short blurb shown on the billing screen's item detail modal. */
  description: string | null;
  priceMinor: number;
  costMinor: number;
  stockQty: number;
  categoryId: number | null;
  categoryName: string | null;
  lowStockThreshold: number;
  isActive: boolean;
  /** `stockQty <= lowStockThreshold`, computed on the Rust side. */
  isLowStock: boolean;
  /** Filename under the product-image store, or `null` if no photo is set.
   * Fetch the displayable data URL with `inventoryService.getItemImage`. */
  imagePath: string | null;
  /** Sold by typing a rupee amount rather than a quantity on the billing
   * screen (loose groceries — channa, rice, dry fruits) — the billing
   * screen divides the amount by `priceMinor` to get the qty. Not every
   * item qualifies (a bottled soft drink doesn't), so this is opt-in per
   * item, set from this add/edit form. */
  soldByAmount: boolean;
  /** Display unit for this item's quantity (e.g. "kg"), shown on the cart
   * line and receipt. `null` for a normal per-piece item. */
  unit: string | null;
  /** The kitchen/prep counter this item's KOT token prints to, or `null` if
   * this item doesn't need one (e.g. roti, in a client's workflow — see
   * `Counter` and the Tables module's token feature). */
  counterId: number | null;
  counterName: string | null;
  /** The topping group offered when this item is added to the cart. */
  toppingCategoryId: number | null;
  /** This item is itself a topping (its category is a topping group). */
  isTopping: boolean;
  /** "Buy `promoBuyQty` get `promoFreeQty` free" of `promoFreeItemId` (null =
   * this item). All `null` = no offer. See `utils/promotions.ts`. */
  promoBuyQty: number | null;
  promoFreeQty: number | null;
  promoFreeItemId: number | null;
  subCategoryId: number | null;
  manufacturerId: number | null;
  locationId: number | null;
  /** Sold without counting stock; `stockQty` is then a large stand-in. */
  isService: boolean;
  /** Per-product discount, 0-100 (0 = none). */
  discountPercent: number;
  /** What one unit sells for after `discountPercent` — computed in Rust, so
   * the cart charges exactly what the server bills. */
  sellPriceMinor: number;
  /** A deal (bundle) — see `Deal`. */
  isDeal: boolean;
  /** Never sold unless the Main Counter or the cloud can check its stock. */
  onlineOnly: boolean;
  /** Offline, sold only from this counter's share of the stock. */
  offlineQuota: boolean;
  /** Deals only: weekday bitmask (Mon=1 … Sun=64); null/0 = every day. */
  dealDays: number | null;
  /** Deals only: daily window "HH:MM"; both null = all day. */
  dealTimeFrom: string | null;
  dealTimeTo: string | null;
}

export interface DealComponent {
  itemId: number;
  name: string;
  qty: number;
  unit: string | null;
}

/** A deal: an item made of other items, sold at its own price. */
export interface Deal extends Item {
  components: DealComponent[];
}

export interface DealInput {
  name: string;
  priceMinor: number;
  categoryId: number | null;
  description: string | null;
  counterId: number | null;
  discountPercent: number;
  isActive: boolean;
  dealDays: number | null;
  dealTimeFrom: string | null;
  dealTimeTo: string | null;
  components: { itemId: number; qty: number }[];
}

/** Everything the add/edit form submits — used for both create and update. */
export interface ItemInput {
  name: string;
  barcode: string | null;
  shortCode: string | null;
  description: string | null;
  priceMinor: number;
  costMinor: number;
  stockQty: number;
  categoryId: number | null;
  lowStockThreshold: number;
  imagePath: string | null;
  soldByAmount: boolean;
  unit: string | null;
  /** Counter this item's token prints to, or `null` for a token-less item. */
  counterId: number | null;
  toppingCategoryId: number | null;
  promoBuyQty: number | null;
  promoFreeQty: number | null;
  promoFreeItemId: number | null;
  /** Per-product discount percent, 0 = none. */
  discountPercent: number;
  onlineOnly: boolean;
  offlineQuota: boolean;
  /** On an edit: the stock the form loaded. The difference typed is what is
   * applied, so sales made meanwhile (here or on another counter) stay. */
  originalStockQty?: number;
}

/** Result of a bulk CSV import — see `db::csv_import` on the Rust side. */
export interface ImportRowError {
  /** 1-based, counting the header as row 1 — matches what a spreadsheet
   * program shows for that row. */
  row: number;
  message: string;
}

export interface ImportSummary {
  imported: number;
  errors: ImportRowError[];
}

export interface ItemQuery {
  search?: string;
  categoryId?: number;
  includeInactive?: boolean;
}

export type DeleteOutcome = "deleted" | "archived";
