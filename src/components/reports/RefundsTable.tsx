import { useState } from "react";
import { Download, Printer } from "lucide-react";
import { formatMinor } from "../../utils/format";
import { printRefundThermal } from "../../services/refundsService";
import type { AppConfig, RefundsSummary } from "../../types";

interface RefundsTableProps {
  data: RefundsSummary | null;
  currency: string;
  isLoading: boolean;
  /** For the PDF; the data is already in the row, so no command is called. */
  config: AppConfig;
  /** Thermal reprint calls an Owner/Admin command, so cashiers don't get the button. */
  canPrint: boolean;
}

/** Refund no, original sale (receipt, order, date, cashier, payment, total), item(s) refunded, reason, processed by, date/time, amount —
 * already sorted most recent first server-side — with a visually distinct
 * grand total row, matching the style of the other report tables on this
 * screen (see `TableWiseSalesTable`). One row per refund; a refund with
 * several items lists them together in one cell rather than splitting into
 * multiple rows, since a receipt # only applies once per refund. */
export function RefundsTable({ data, currency, isLoading, config, canPrint }: RefundsTableProps) {
  const [status, setStatus] = useState<string | null>(null);

  const pdf = async (refund: RefundsSummary["refunds"][number]) => {
    try {
      const { downloadRefundPdf } = await import("../../utils/refundPdf");
      await downloadRefundPdf(refund, config);
    } catch (e) {
      setStatus(`Could not prepare the PDF: ${(e as Error).message}`);
    }
  };
  const print = async (id: number) => {
    setStatus(null);
    try {
      await printRefundThermal(id);
      setStatus("Sent to thermal printer.");
    } catch (e) {
      setStatus(`${(e as Error).message} — try the PDF instead.`);
    }
  };

  return (
    <div className="overflow-x-auto rounded-2xl border border-line bg-surface">
      <div className="border-b border-line px-5 py-5">
        <h3 className="text-sm font-semibold text-fg">Refunds</h3>
        <p className="mt-0.5 text-xs text-fg-muted">Every refund recorded in this range, most recent first.</p>
        {status && <p className="mt-1 text-xs text-fg-muted">{status}</p>}
      </div>

      {isLoading ? (
        <div className="space-y-2 p-4">
          {Array.from({ length: 4 }).map((_, i) => (
            <div key={i} className="h-8 animate-pulse rounded bg-surface-2" />
          ))}
        </div>
      ) : !data || data.refunds.length === 0 ? (
        <p className="px-4 py-10 text-center text-sm text-fg-muted">No refunds in this range</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-line bg-surface-2/50 text-xs font-semibold text-fg-2">
              <tr>
                <th className="px-4 py-3.5 font-semibold">Refund</th>
                <th className="px-4 py-3.5 font-semibold">Original sale</th>
                <th className="px-4 py-3.5 font-semibold">Item(s)</th>
                <th className="px-4 py-3.5 font-semibold">Reason</th>
                <th className="px-4 py-3.5 font-semibold">Processed by</th>
                <th className="px-4 py-3.5 font-semibold">Date</th>
                <th className="px-4 py-3.5 text-right font-semibold">Amount</th>
                <th className="px-4 py-3.5" />
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {data.refunds.map((refund) => (
                <tr key={refund.id}>
                  <td className="px-4 py-3.5 font-medium text-fg">{refund.receiptNo}</td>
                  <td className="px-4 py-3.5 text-fg-2">
                    <span className="font-medium">{refund.sale.receiptNo}</span>
                    {refund.sale.orderNo != null && <span className="text-fg-muted"> · order {refund.sale.orderNo}</span>}
                    <span className="block text-xs text-fg-muted">
                      {refund.sale.createdAt} · {refund.sale.cashierName ?? "—"} · {refund.sale.paymentMethod} ·{" "}
                      {formatMinor(refund.sale.totalMinor, currency)}
                    </span>
                  </td>
                  <td className="max-w-xs px-4 py-3.5 text-fg-2">
                    {refund.items.map((line) => `${line.itemName} ×${line.qtyRefunded}`).join(", ")}
                  </td>
                  <td className="px-4 py-3.5 text-fg-muted">{refund.reason ?? "—"}</td>
                  <td className="px-4 py-3.5 text-fg-muted">{refund.refundedByName ?? "—"}</td>
                  <td className="px-4 py-3.5 whitespace-nowrap text-fg-muted">{refund.createdAt}</td>
                  <td className="px-4 py-3.5 whitespace-nowrap text-right font-bold text-fg tabular-nums">
                    {formatMinor(refund.totalRefundAmountMinor, currency)}
                  </td>
                  <td className="whitespace-nowrap px-4 py-3.5 text-right">
                    {canPrint && (
                      <button type="button" onClick={() => void print(refund.id)} title="Print receipt" className="rounded-lg p-1.5 text-fg-muted hover:bg-surface-3 hover:text-fg-2">
                        <Printer className="h-4 w-4" />
                      </button>
                    )}
                    <button type="button" onClick={() => void pdf(refund)} title="Download PDF" className="rounded-lg p-1.5 text-fg-muted hover:bg-surface-3 hover:text-fg-2">
                      <Download className="h-4 w-4" />
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
            <tfoot>
              <tr className="border-t-2 border-line-strong bg-surface-2">
                <td className="px-4 py-3.5 text-sm font-bold text-fg" colSpan={6}>
                  Grand Total
                </td>
                <td className="px-4 py-3.5 text-right text-sm font-bold text-fg">
                  {formatMinor(data.grandTotalRefundedMinor, currency)}
                </td>
                <td />
              </tr>
            </tfoot>
          </table>
        </div>
      )}
    </div>
  );
}
