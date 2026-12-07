/** Money fields cross IPC as integer minor units, matching the Rust side. */

export interface RefundableLine {
  saleItemId: number;
  itemId: number;
  itemName: string;
  qty: number;
  priceAtSaleMinor: number;
  qtyAlreadyRefunded: number;
  /** `qty - qtyAlreadyRefunded` — the UI's upper bound on this line. */
  qtyRefundable: number;
}

/** The original sale as a refund names it. */
export interface SaleRef {
  saleId: number;
  /** What the customer's receipt shows (`C2-12`). */
  receiptNo: string;
  orderNo: number | null;
  createdAt: string;
  cashierName: string | null;
  paymentMethod: string;
  totalMinor: number;
}

export interface RefundableSale {
  saleId: number;
  receiptNo: string;
  orderNo: number | null;
  cashierName: string | null;
  createdAt: string;
  totalMinor: number;
  /** Sale-level discount and the lines' sum: a refund pays back each line
   * prorated by (subtotal - discount) / subtotal. */
  discountMinor: number;
  subtotalMinor: number;
  paymentMethod: string;
  items: RefundableLine[];
}

export interface RefundLineInput {
  saleItemId: number;
  qty: number;
  amountMinor: number;
}

export interface RefundLine {
  saleItemId: number;
  itemId: number;
  itemName: string;
  qtyRefunded: number;
  amountRefundedMinor: number;
}

export interface Refund {
  id: number;
  /** The refund's own receipt-style number (`C2-5`). */
  receiptNo: string;
  originalSaleId: number;
  sale: SaleRef;
  refundedBy: number | null;
  refundedByName: string | null;
  reason: string | null;
  totalRefundAmountMinor: number;
  createdAt: string;
  items: RefundLine[];
}
