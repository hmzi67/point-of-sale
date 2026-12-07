import { create } from "zustand";
import type { CheckoutMode, Customer, DeliveryDetails, Item, ParkedCartLine } from "../types";
import { defaultDueDate, type SplitRow } from "../utils/checkoutPayments";
import { isDealAvailable } from "../utils/deals";
import { minorToDecimal, roundQty } from "../utils/format";

export interface CartEntry {
  itemId: number;
  name: string;
  barcode: string | null;
  /** Price at the moment the item was added — a live re-price still happens
   * server-side at checkout, this is only for the on-screen running total. */
  priceMinor: number;
  stockQty: number;
  qty: number;
  /** Filename under the product-image store, for the cart row's thumbnail —
   * same field `Item.imagePath` carries, just copied onto the cart line. */
  imagePath: string | null;
  /** A cashier's free-text note on this line (e.g. "no onions"). Empty
   * string, not `null`, when unset — matches every text `<input>`'s value. */
  notes: string;
  /** Copied from `Item.soldByAmount` at add time — lets the cart row and
   * `setQty`/`updateLine`'s clamping tell a normal per-piece line (whole
   * numbers only) from a loose/weighed one (fractional qty allowed). */
  soldByAmount: boolean;
  /** Copied from `Item.unit` — display only, e.g. "kg" on the cart row. */
  unit: string | null;
  /** Copied from `Item` — the topping group this line can add toppings from. */
  toppingCategoryId: number | null;
  /** Copied from `Item` — this line is itself a topping. */
  isTopping: boolean;
  /** The item's price before its own discount; equals `priceMinor` when it
   * has none. `priceMinor` is what is charged (`Item.sellPriceMinor`). */
  listPriceMinor: number;
  /** The item's own discount (0 = none), shown as "applied" on the line. */
  discountPercent: number;
  /** Copied from `Item` — the line is a deal (bundle). */
  isDeal: boolean;
  /** Copied from `Item` — its "buy X get Y free" offer (null = none). The
   * cart totals read it off every line, so a resumed cart needs no lookup. */
  promoBuyQty: number | null;
  promoFreeQty: number | null;
  promoFreeItemId: number | null;
}

/** A new cart line for `item` at `qty`, charged at its discounted price —
 * the same `sell_price_minor` the server bills. */
function newEntry(item: Item, qty: number): CartEntry {
  return {
    itemId: item.id,
    name: item.name,
    barcode: item.barcode,
    priceMinor: item.sellPriceMinor,
    listPriceMinor: item.priceMinor,
    discountPercent: item.discountPercent,
    isDeal: item.isDeal,
    promoBuyQty: item.promoBuyQty,
    promoFreeQty: item.promoFreeQty,
    promoFreeItemId: item.promoFreeItemId,
    stockQty: item.stockQty,
    imagePath: item.imagePath,
    qty,
    notes: "",
    soldByAmount: item.soldByAmount,
    unit: item.unit,
    toppingCategoryId: item.toppingCategoryId,
    isTopping: item.isTopping,
  };
}

/** The smallest a line's qty may ever clamp down to — 1 whole unit for a
 * normal item, a token 0.01 for a `soldByAmount` line (there's no
 * meaningful "1" for a fractional-quantity item, and a cashier must still
 * be able to fine-tune it down after weighing on a scale). */
function minQty(entry: Pick<CartEntry, "soldByAmount">): number {
  return entry.soldByAmount ? 0.01 : 1;
}

/** The keyboard fast-billing arrow-key qty step — always a whole unit, same
 * as the mouse +/- stepper, for every line including a `soldByAmount` one.
 * Left/Right is a quantity control, not the amount one — typing a rupee
 * amount is what the Enter popup is for (see `ItemAmountEntryModal`); the
 * arrow keys just nudge the piece count up/down from there. */
function qtyStep(): number {
  return 1;
}

export type DiscountMode = "flat" | "percent";

interface BillingState {
  /** Keyed by itemId, not an array — a `CartRow` subscribes to its own entry
   * (`state.cart[itemId]`) so editing one line's quantity never re-renders
   * every other row. `cartOrder` is the stable id list the cart panel maps
   * over for row order, kept separate so it only changes on add/remove. */
  cart: Record<number, CartEntry>;
  cartOrder: number[];

  /** The keyboard fast-billing "active line" — highlighted in the cart panel,
   * and the target of the arrow-key qty adjust and Delete/Backspace remove
   * shortcuts. `null` when nothing's selected (empty cart, or the active
   * line was just removed). Not touched by mouse interactions — a cashier
   * clicking a stepper doesn't fight the keyboard flow for this. */
  activeLineItemId: number | null;

  discountMode: DiscountMode;
  /** Raw input value: a currency amount when `discountMode` is "flat", a
   * whole percentage 0–100 when "percent". */
  discountValue: number;

  /** A single method, `split` (see `splitRows`) or `credit` (pay later). */
  paymentMethod: CheckoutMode;
  /** The split-payment editor's rows, used when `paymentMethod` is `split`. */
  splitRows: SplitRow[];
  setSplitRows: (rows: SplitRow[]) => void;
  /** When any of the bill is on credit, the date it's due. */
  dueDate: string;
  setDueDate: (date: string) => void;
  /** The customer account this sale is for (the `customers` module) —
   * required for any pay-later part. Selecting one also sets `customerName`. */
  customer: Customer | null;
  setCustomer: (customer: Customer | null) => void;
  /** Per-sale switches: charge no tax / waive the service charge. */
  taxExempt: boolean;
  setTaxExempt: (exempt: boolean) => void;
  serviceWaived: boolean;
  setServiceWaived: (waived: boolean) => void;
  /** Cash tendered / given by customer when paymentMethod is 'cash'. Null means exact/default. */
  tenderedAmount: number | null;
  setTenderedAmount: (amount: number | null) => void;
  /** Selected dine-in table, or `null` for a counter sale. Only meaningful
   * when the `tables` module is enabled. */
  tableId: number | null;

  /** Cashier-typed label for the current order (e.g. a customer's name).
   * Empty string falls back to a generic display like "Counter Sale" in the
   * UI — there's no customer-management table behind this, it's just a
   * label attached to this one draft order. */
  customerName: string;
  /** If current cart was resumed from an active order (takeaway or table order). */
  activeOrderId: number | null;
  activeOrderVersion: number | null;
  /** The resumed order's own number, shown in the checkout header. */
  activeOrderNo: number | null;
  /** The resumed order's note and prep time, prefilled when it's held again. */
  activeOrderHold: { notes: string; prepMinutes: number } | null;
  setActiveOrder: (
    orderId: number | null,
    version: number | null,
    orderNo?: number | null,
    hold?: { notes: string; prepMinutes: number } | null,
  ) => void;
  /** Bumped every time the draft is cleared (completed, held or reset), so
   * the checkout header re-reads the shift's next order number. */
  draftGeneration: number;
  /** A refusal the cashier should see (e.g. a deal outside its hours); BillingPage shows and clears it. */
  notice: string | null;
  setNotice: (notice: string | null) => void;

  /** Quick-add: +1 to an existing line (keeping its notes), or a fresh line
   * at qty 1. Used by the barcode-scan/search path and the item card's
   * "Add to Cart" button — no mouse, no modal. */
  addItem: (item: Item) => void;
  /** "By Amount" entry for a `soldByAmount` item: computes qty from a
   * rupee amount (amountMinor ÷ item.priceMinor, rounded to 2dp — see
   * `ItemAmountEntryModal`) and SETS the line to exactly that qty —
   * replacing whatever qty was there, not adding to it. The normal trigger
   * (`useFastBillingHotkeys`'s Enter-on-active-line) only ever fires for a
   * line already in the cart (added at qty 0 by `addItem`), but this also
   * creates the line if it somehow isn't there yet, at that same computed
   * qty. Does nothing for an item that isn't `soldByAmount` — the caller
   * only ever opens the popup for one, but this is the same defensive floor
   * `addItem` has via `item.stockQty <= 0`. */
  addItemByAmount: (item: Item, amountMinor: number) => void;
  /** A weight-scale barcode's line: adds `qty` (possibly fractional) of
   * `item`, capped at stock. */
  addItemQty: (item: Item, qty: number) => void;
  /** The cart row's notes-pencil "edit" flow: sets (not adds) qty and notes
   * to exactly the given values, since this is editing an existing line
   * rather than adding more of it. */
  updateLine: (itemId: number, qty: number, notes: string) => void;
  setQty: (itemId: number, qty: number) => void;
  removeItem: (itemId: number) => void;

  /** Keyboard fast-billing: selects one cart line as "active" (or clears the
   * selection with `null`). */
  setActiveLine: (itemId: number | null) => void;
  /** Moves the active selection up (`-1`) or down (`1`) through `cartOrder`.
   * No active line yet picks the first (down) or last (up) line; already at
   * an end just stays put rather than wrapping, matching how a spreadsheet's
   * arrow keys behave at a sheet's edge. A no-op on an empty cart. */
  moveActiveLine: (direction: -1 | 1) => void;
  /** Adjusts the active line's qty by one step (see `qtyStep`) in the given
   * direction, reusing the same stock-clamp/remove-at-floor rules the mouse
   * +/- stepper already has. A no-op with nothing active. */
  adjustActiveQty: (direction: -1 | 1) => void;
  /** Removes the active line entirely (same effect as the row's trash icon)
   * and clears the selection. A no-op with nothing active. */
  removeActiveLine: () => void;
  setDiscountMode: (mode: DiscountMode) => void;
  setDiscountValue: (value: number) => void;
  setPaymentMethod: (method: CheckoutMode) => void;
  setTableId: (tableId: number | null) => void;
  setCustomerName: (name: string) => void;
  orderType: "dine_in" | "takeaway" | "delivery" | "third_party_delivery";
  setOrderType: (orderType: "dine_in" | "takeaway" | "delivery" | "third_party_delivery") => void;
  deliveryDetails: DeliveryDetails | null;
  setDeliveryDetails: (details: DeliveryDetails | null) => void;
  /** Replaces the cart with a resumed table order's lines. */
  /** `discountPercent`: the discount was typed as a percent, so it stays one. */
  loadParkedCart: (lines: ParkedCartLine[], discountMinor: number, resolveItem: (id: number) => Item | undefined, discountPercent?: number | null) => void;
  clearCart: () => void;

  /** Which `soldByAmount` item's amount-entry popup is currently open, if
   * any. Transient UI state, not cart data — lives here (rather than as
   * local state in whichever component triggered it) because the trigger
   * (`useFastBillingHotkeys`'s Enter-on-active-line — select a soldByAmount
   * line already in the cart, press Enter) isn't an ancestor of the modal;
   * `BillingPage` mounts the one `ItemAmountEntryModal` that reads this.
   * Same reasoning `tableId`/`customerName` above already established for
   * billing-UI state that isn't itself a cart line. */
  amountEntryItem: Item | null;
  requestAmountEntry: (item: Item) => void;
  cancelAmountEntry: () => void;

  /** The open topping picker: which item it is for and the topping group to
   * offer. Opened by `addItem` for an item with a group, or from its cart
   * row; `BillingPage` mounts the one `ToppingPickerModal` that reads it. */
  toppingPicker: { itemName: string; groupId: number } | null;
  openToppingPicker: (itemName: string, groupId: number) => void;
  closeToppingPicker: () => void;
}

const initialCartState = {
  cart: {} as Record<number, CartEntry>,
  cartOrder: [] as number[],
  activeLineItemId: null as number | null,
  discountMode: "flat" as DiscountMode,
  discountValue: 0,
  tableId: null as number | null,
  customerName: "",
  orderType: "takeaway" as "dine_in" | "takeaway" | "delivery" | "third_party_delivery",
  deliveryDetails: null as DeliveryDetails | null,
  activeOrderId: null as number | null,
  activeOrderVersion: null as number | null,
  activeOrderNo: null as number | null,
  activeOrderHold: null as { notes: string; prepMinutes: number } | null,
  tenderedAmount: null as number | null,
  splitRows: [] as SplitRow[],
  customer: null as Customer | null,
  taxExempt: false,
  serviceWaived: false,
};

export const useBillingStore = create<BillingState>((set) => ({
  ...initialCartState,
  paymentMethod: "cash" as CheckoutMode,
  dueDate: defaultDueDate(),
  draftGeneration: 0,
  notice: null,
  setNotice: (notice) => set({ notice }),
  amountEntryItem: null,
  toppingPicker: null,
  openToppingPicker: (itemName, groupId) => set({ toppingPicker: { itemName, groupId } }),
  closeToppingPicker: () => set({ toppingPicker: null }),
  setActiveOrder: (activeOrderId, activeOrderVersion, activeOrderNo = null, activeOrderHold = null) =>
    set({ activeOrderId, activeOrderVersion, activeOrderNo, activeOrderHold }),
  setOrderType: (orderType) => set({ orderType }),
  setDeliveryDetails: (deliveryDetails) => set({ deliveryDetails }),

  addItem: (item) => {
    if (item.stockQty <= 0) return;
    // shortcut: enforced in the UI only (a cashier can discount anyway); add a Rust check in create_sale if it must be strict.
    if (!isDealAvailable(item, new Date())) {
      set({ notice: `${item.name} is not available right now.` });
      return;
    }

    set((state) => {
      const existing = state.cart[item.id];
      if (existing) {
        // A soldByAmount line's qty is only ever set via the amount popup
        // (Enter on the active cart line) — a repeat card click while it's
        // already in the cart just leaves it alone rather than silently
        // stacking a meaningless "+1 unit" onto a weighed/loose line.
        if (item.soldByAmount) return state;
        const qty = Math.min(existing.qty + 1, item.stockQty);
        return { cart: { ...state.cart, [item.id]: { ...existing, qty } } };
      }

      // A soldByAmount item starts at 0, not 1 — the card's single "Add
      // to Cart" button just puts it on the ticket; the cashier then
      // selects the line and presses Enter to type the actual amount
      // (see `useFastBillingHotkeys`/`ItemAmountEntryModal`). A plain
      // per-piece item still starts at 1, same as always.
      const entry = newEntry(item, item.soldByAmount ? 0 : 1);
      return {
        cart: { ...state.cart, [item.id]: entry },
        cartOrder: [...state.cartOrder, item.id],
      };
    });
    // Toppings are offered on every add of an item that has a group — each
    // pick lands as its own (priced, stocked) cart line.
    if (item.toppingCategoryId !== null && !item.soldByAmount) {
      set({ toppingPicker: { itemName: item.name, groupId: item.toppingCategoryId } });
    }
  },

  addItemByAmount: (item, amountMinor) => {
    if (!item.soldByAmount || item.sellPriceMinor <= 0 || amountMinor <= 0 || item.stockQty <= 0) return;

    // Deliberately NOT rounded. The server charges `round(price × qty)`
    // (see `db::sales::create_sale`), so any rounding of qty here lands
    // straight on the customer's bill: at 300.00/unit, a typed 100 became
    // qty 0.33 and billed 99.00, and a typed 50 became qty 0.17 and billed
    // *51.00* — the error ran in both directions, overcharging as readily
    // as undercharging.
    //
    // Carrying the full-precision quotient makes `price × qty` reduce back
    // to the typed amount exactly: f64's relative error here is ~1e-16, so
    // the product lands within a billionth of a minor unit of the amount and
    // `.round()` recovers it precisely. Display is unaffected — `formatQty`
    // and `printer::layout::format_qty` still show 2dp — and `sale_items.qty`
    // / `items.stock_qty` are both REAL, so the exact figure survives
    // storage and the stock decrement.
    const rawQty = amountMinor / item.sellPriceMinor;
    const qty = Math.min(rawQty, item.stockQty);

    set((state) => {
      const existing = state.cart[item.id];
      if (existing) {
        // SET, not add — typing 50 always means "this line is worth 50
        // now", regardless of whatever qty (0, or a previously-set amount)
        // was there before.
        return { cart: { ...state.cart, [item.id]: { ...existing, qty } } };
      }

      const entry = newEntry(item, qty);
      return {
        cart: { ...state.cart, [item.id]: entry },
        cartOrder: [...state.cartOrder, item.id],
      };
    });
  },

  addItemQty: (item, qty) => {
    if (item.stockQty <= 0 || qty <= 0) return;
    set((state) => {
      const existing = state.cart[item.id];
      const next = Math.min((existing?.qty ?? 0) + qty, item.stockQty);
      const entry: CartEntry = existing
        ? { ...existing, qty: next, soldByAmount: existing.soldByAmount || !Number.isInteger(next) }
        : // A weighed line is fractional even for an item not set up as
          // sold-by-amount, and must stay editable as one.
          { ...newEntry(item, next), soldByAmount: item.soldByAmount || !Number.isInteger(next) };
      return {
        cart: { ...state.cart, [item.id]: entry },
        cartOrder: existing ? state.cartOrder : [...state.cartOrder, item.id],
      };
    });
  },

  updateLine: (itemId, qty, notes) => {
    set((state) => {
      const existing = state.cart[itemId];
      if (!existing) return state;
      const clamped = Math.max(minQty(existing), Math.min(qty, existing.stockQty));
      return { cart: { ...state.cart, [itemId]: { ...existing, qty: clamped, notes } } };
    });
  },

  setQty: (itemId, qty) => {
    set((state) => {
      const existing = state.cart[itemId];
      if (!existing) return state;
      const clamped = Math.max(minQty(existing), Math.min(qty, existing.stockQty));
      return { cart: { ...state.cart, [itemId]: { ...existing, qty: clamped } } };
    });
  },

  removeItem: (itemId) => {
    set((state) => {
      const { [itemId]: _removed, ...rest } = state.cart;
      return {
        cart: rest,
        cartOrder: state.cartOrder.filter((id) => id !== itemId),
        activeLineItemId: state.activeLineItemId === itemId ? null : state.activeLineItemId,
      };
    });
  },

  setActiveLine: (itemId) => set({ activeLineItemId: itemId }),

  moveActiveLine: (direction) => {
    set((state) => {
      if (state.cartOrder.length === 0) return state;
      const currentIndex = state.activeLineItemId === null ? -1 : state.cartOrder.indexOf(state.activeLineItemId);

      let nextIndex: number;
      if (currentIndex === -1) {
        nextIndex = direction === 1 ? 0 : state.cartOrder.length - 1;
      } else {
        nextIndex = Math.max(0, Math.min(state.cartOrder.length - 1, currentIndex + direction));
      }

      return { activeLineItemId: state.cartOrder[nextIndex] };
    });
  },

  adjustActiveQty: (direction) => {
    set((state) => {
      if (state.activeLineItemId === null) return state;
      const entry = state.cart[state.activeLineItemId];
      if (!entry) return state;

      const step = qtyStep();
      const nextQty = roundQty(entry.qty + direction * step);

      // Same floor behavior as the mouse stepper (CartRow/ItemCard): dropping
      // at or below the minimum removes the line outright rather than
      // clamping to a value the cashier didn't ask for.
      if (nextQty < minQty(entry)) {
        const { [state.activeLineItemId]: _removed, ...rest } = state.cart;
        return {
          cart: rest,
          cartOrder: state.cartOrder.filter((id) => id !== state.activeLineItemId),
          activeLineItemId: null,
        };
      }

      const clamped = Math.min(nextQty, entry.stockQty);
      return { cart: { ...state.cart, [state.activeLineItemId]: { ...entry, qty: clamped } } };
    });
  },

  removeActiveLine: () => {
    set((state) => {
      if (state.activeLineItemId === null) return state;
      const { [state.activeLineItemId]: _removed, ...rest } = state.cart;
      return {
        cart: rest,
        cartOrder: state.cartOrder.filter((id) => id !== state.activeLineItemId),
        activeLineItemId: null,
      };
    });
  },

  setDiscountMode: (discountMode) => set({ discountMode, discountValue: 0 }),
  setDiscountValue: (discountValue) => set({ discountValue: Math.max(0, discountValue) }),
  setPaymentMethod: (paymentMethod) =>
    set((state) => ({
      paymentMethod,
      splitRows:
        paymentMethod === "split" && state.splitRows.length === 0 ? [{ method: "cash", amount: "" }] : state.splitRows,
    })),
  setSplitRows: (splitRows) => set({ splitRows }),
  setDueDate: (dueDate) => set({ dueDate }),
  setCustomer: (customer) => set({ customer, customerName: customer?.name ?? "" }),
  setTaxExempt: (taxExempt) => set({ taxExempt }),
  setServiceWaived: (serviceWaived) => set({ serviceWaived }),
  setTenderedAmount: (tenderedAmount) => set({ tenderedAmount }),
  setTableId: (tableId) => set({ tableId }),
  setCustomerName: (customerName) => set({ customerName }),

  loadParkedCart: (lines, discountMinor, resolveItem, discountPercent = null) => {
    const cart: Record<number, CartEntry> = {};
    const cartOrder: number[] = [];

    for (const line of lines) {
      const item = resolveItem(line.itemId);
      if (!item) continue; // item was deleted since the cart was parked
      cart[line.itemId] = {
        ...newEntry(item, Math.min(line.qty, Math.max(item.stockQty, item.soldByAmount ? 0.01 : 1))),
        // A parked table order doesn't carry per-line notes today (see
        // `ParkedCartLine` on the Rust side) — resuming one just starts
        // each line with no note. A resumed order's lines keep theirs.
        notes: line.notes ?? "",
      };
      cartOrder.push(line.itemId);
    }

    set({
      cart,
      cartOrder,
      activeLineItemId: null,
      discountMode: discountPercent !== null ? "percent" : "flat",
      discountValue: discountPercent ?? minorToDecimal(discountMinor),
    });
  },

  clearCart: () =>
    set((state) => ({
      ...initialCartState,
      // A split or pay-later bill is a one-off; the next sale starts plain.
      paymentMethod: state.paymentMethod === "split" || state.paymentMethod === "credit" ? "cash" : state.paymentMethod,
      dueDate: defaultDueDate(),
      draftGeneration: state.draftGeneration + 1,
    })),

  requestAmountEntry: (item) => set({ amountEntryItem: item }),
  cancelAmountEntry: () => set({ amountEntryItem: null }),
}));
