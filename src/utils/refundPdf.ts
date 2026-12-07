import type { jsPDF } from "jspdf";
import { formatMinor } from "./format";
import { downloadPdf } from "./pdfExport";
import {
  drawFooter,
  drawHeader,
  drawTable,
  drawTotalsBlock,
  estimateReceiptHeightMm,
  MARGIN_MM,
  newReceiptDoc,
  PAGE_WIDTH_MM,
} from "./printLayout";
import type { AppConfig, Refund } from "../types";

/** The "Original sale" block shared by every refund PDF: the receipt/order
 * number the customer holds, when, who, how paid and the sale total. */
export function drawOriginalSale(doc: jsPDF, y: number, refund: Refund, currency: string): number {
  const sale = refund.sale;
  const lines = [
    `Receipt: ${sale.receiptNo}`,
    ...(sale.orderNo != null ? [`Order no: ${sale.orderNo}`] : []),
    `Date: ${sale.createdAt}`,
    ...(sale.cashierName ? [`Cashier: ${sale.cashierName}`] : []),
    `Payment: ${sale.paymentMethod}`,
    `Sale total: ${formatMinor(sale.totalMinor, currency)}`,
  ];
  doc.setFontSize(8);
  doc.setFont("helvetica", "bold");
  doc.text("Original sale", MARGIN_MM, y);
  doc.setFont("helvetica", "normal");
  y += 4;
  for (const line of lines) {
    doc.text(line, MARGIN_MM, y, { maxWidth: PAGE_WIDTH_MM - MARGIN_MM * 2 });
    y += 3.6;
  }
  return y + 2;
}

/** Builds the "Refund Details" receipt PDF: original-sale block, item/amount lines, Total
 * Refund at the bottom — the PDF-fallback twin of `printer::escpos::
 * build_refund_bytes`. */
export function buildRefundPdf(refund: Refund, config: AppConfig): jsPDF {
  const estimatedHeightMm = estimateReceiptHeightMm(refund.items.length * 6 + 52, config.receiptFooter);
  const doc = newReceiptDoc(estimatedHeightMm);

  const subtitle = ["REFUND", `Refund ${refund.receiptNo}`, refund.createdAt];
  if (refund.refundedByName) subtitle.push(`By: ${refund.refundedByName}`);
  if (config.phone) subtitle.unshift(config.phone);
  let y = drawHeader(doc, config.businessName, subtitle);
  y = drawOriginalSale(doc, y, refund, config.currency);

  y = drawTable(
    doc,
    y,
    ["Item", "Qty", "Amount"],
    refund.items.map((line) => [
      line.itemName,
      String(line.qtyRefunded),
      formatMinor(line.amountRefundedMinor, config.currency),
    ]),
  );

  if (refund.reason) {
    doc.setFontSize(8);
    doc.text(`Reason: ${refund.reason}`, MARGIN_MM, y, { maxWidth: PAGE_WIDTH_MM - MARGIN_MM * 2 });
    y += 6;
  }

  y = drawTotalsBlock(doc, y, [], "Total Refund", formatMinor(refund.totalRefundAmountMinor, config.currency));

  drawFooter(doc, y, config.receiptFooter);
  return doc;
}

export function downloadRefundPdf(refund: Refund, config: AppConfig): Promise<boolean> {
  return downloadPdf(buildRefundPdf(refund, config), `refund-${refund.receiptNo}.pdf`);
}
