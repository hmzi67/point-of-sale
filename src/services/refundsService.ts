import type { Refund, RefundableSale, RefundLineInput, SaleRef } from "../types";
import { call } from "./tauriClient";

/** The original sale plus, per line, how much of it is still refundable. */
export function getSaleForRefund(saleId: number): Promise<RefundableSale> {
  return call<RefundableSale>("refunds_get_sale", { saleId });
}

/** Creates a refund — re-validated server-side against the live sale/prior
 * refunds; also puts the refunded quantity back onto stock. `refundedBy` is
 * never sent — the server always uses the signed-in caller. */
export function createRefund(saleId: number, items: RefundLineInput[], reason: string | null): Promise<Refund> {
  return call<Refund>("refunds_create", { saleId, items, reason });
}

/** Re-fetches a previously created refund — used to reprint its receipt. */
export function getRefund(refundId: number): Promise<Refund> {
  return call<Refund>("refunds_get", { refundId });
}

/** Prints the "Refund Details" receipt on this installation's configured thermal printer (see `billingService.printReceiptThermal`). */
export function printRefundThermal(refundId: number): Promise<void> {
  return call<void>("refunds_print_thermal", { refundId });
}

/** Every refund already made on a sale, newest first. */
export function listRefundsForSale(saleId: number): Promise<Refund[]> {
  return call<Refund[]>("refunds_list_for_sale", { saleId });
}

/** Finds sales by receipt number (C2-12), sale/order number or YYYY-MM-DD; empty = most recent. */
export function findSalesForRefund(query: string, limit = 30): Promise<SaleRef[]> {
  return call<SaleRef[]>("refunds_find_sales", { query, limit });
}
