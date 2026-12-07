import { useEffect, useState } from "react";
import { Download, Printer, ReceiptText, Search, X } from "lucide-react";
import { createRefund, findSalesForRefund, getSaleForRefund, listRefundsForSale, printRefundThermal } from "../../services/refundsService";
import { formatMinor, formatQty } from "../../utils/format";
import type { AppConfig, Refund, RefundableLine, RefundableSale, SaleRef } from "../../types";
import { ModalOverlay } from "../ui/ModalOverlay";
import { runAction } from "../../utils/runAction";
import { lineTotalMinor } from "../../utils/billingTotals";

interface RefundModalProps {
  config: AppConfig;
  onClose: () => void;
  /** Called once a refund is successfully created, so the caller can
   * refresh anything that depends on stock (the item grid) or today's
   * totals — the refund itself already restored stock server-side; this is
   * just "go re-fetch what changed". */
  onRefunded: () => void;
}

type Step = "search" | "pick" | "done";

/** Owner/Admin refund flow: search/select the original sale, choose which
 * items/quantities to refund (accounting for any prior partial refund),
 * optional reason, confirm — then offers to print the "Refund Details"
 * receipt. Server-side validation (`refunds_create`) is the real guard —
 * this UI's qty caps are a courtesy, not the enforcement. */
export function RefundModal({ config, onClose, onRefunded }: RefundModalProps) {
  const [step, setStep] = useState<Step>("search");

  const [query, setQuery] = useState("");
  const [foundSales, setFoundSales] = useState<SaleRef[]>([]);
  const [earlierRefunds, setEarlierRefunds] = useState<Refund[]>([]);
  const [searchError, setSearchError] = useState<string | null>(null);

  const [sale, setSale] = useState<RefundableSale | null>(null);
  const [qtyByLine, setQtyByLine] = useState<Record<number, number>>({});
  const [reason, setReason] = useState("");
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [refund, setRefund] = useState<Refund | null>(null);
  const [printStatus, setPrintStatus] = useState<string | null>(null);

  // Debounced server search: receipt no (C2-12), sale/order no, or a date. The list is
  // always shown, never auto-picked — order numbers repeat per shift/day.
  useEffect(() => {
    let stale = false;
    const timer = setTimeout(() => {
      findSalesForRefund(query.trim(), 30)
        .then((rows) => {
          if (stale) return;
          setSearchError(null);
          setFoundSales(rows);
        })
        .catch((e: Error) => !stale && setSearchError(e.message));
    }, 250);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [query]);

  const selectSale = async (saleId: number) => {
    setSearchError(null);
    try {
      const refundable = await getSaleForRefund(saleId);
      setSale(refundable);
      setEarlierRefunds(await listRefundsForSale(saleId).catch(() => []));
      setQtyByLine({});
      setStep("pick");
    } catch (e) {
      setSearchError((e as Error).message);
    }
  };

  const setQty = (line: RefundableLine, qty: number) => {
    const clamped = Math.max(0, Math.min(qty, line.qtyRefundable));
    setQtyByLine((prev) => ({ ...prev, [line.saleItemId]: clamped }));
  };

  // What the customer actually paid for `qty` of a line: its price less its
  // share of the sale's discount (manual + offers), in whole minor units.
  const refundAmountMinor = (line: RefundableLine, qty: number) => {
    const full = lineTotalMinor(qty, line.priceAtSaleMinor);
    if (!sale || sale.discountMinor <= 0 || sale.subtotalMinor <= 0) return full;
    return Math.min(full, Math.floor((full * Math.max(0, sale.subtotalMinor - sale.discountMinor)) / sale.subtotalMinor));
  };

  const linesToRefund = sale
    ? sale.items
        .map((line) => ({ line, qty: qtyByLine[line.saleItemId] ?? 0 }))
        .filter(({ qty }) => qty > 0)
    : [];
  const totalRefundMinor = linesToRefund.reduce(
    (sum, { line, qty }) => sum + refundAmountMinor(line, qty),
    0,
  );

  const submit = async () => {
    if (!sale || linesToRefund.length === 0) return;
    await runAction(setIsSubmitting, setError, async () => {
      const created = await createRefund(
        sale.saleId,
        linesToRefund.map(({ line, qty }) => ({
          saleItemId: line.saleItemId,
          qty,
          amountMinor: refundAmountMinor(line, qty),
        })),
        reason.trim() || null,
      );
      setRefund(created);
      setStep("done");
      onRefunded();
    });
  };

  const downloadPdf = async (target: Refund | null = refund) => {
    if (!target) return;
    try {
      const { downloadRefundPdf } = await import("../../utils/refundPdf");
      await downloadRefundPdf(target, config);
    } catch (e) {
      setPrintStatus(`Could not prepare the PDF: ${(e as Error).message}`);
    }
  };

  const printThermal = async (target: Refund | null = refund) => {
    if (!target) return;
    setPrintStatus(null);
    try {
      await printRefundThermal(target.id);
      setPrintStatus("Sent to thermal printer.");
    } catch (e) {
      setPrintStatus(`${(e as Error).message} — you can download the PDF instead.`);
    }
  };

  return (
    <ModalOverlay>
      <div className="flex max-h-[85dvh] w-full max-w-md flex-col overflow-hidden rounded-3xl bg-surface shadow-soft-lg">
        <div className="flex items-center justify-between border-b border-line px-5 py-3.5">
          <h3 className="flex items-center gap-2 text-sm font-semibold text-fg">
            <ReceiptText className="h-4 w-4 text-accent-text" />
            {step === "search" && "Find a Sale to Refund"}
            {step === "pick" && `Refund Receipt ${sale?.receiptNo}`}
            {step === "done" && "Refund Complete"}
          </h3>
          <button type="button" onClick={onClose} className="rounded-full p-1 text-fg-muted hover:bg-surface-3 hover:text-fg-2">
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-3 overflow-y-auto px-5 py-4">
          {step === "search" && (
            <>
              <div className="relative">
                <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-fg-muted" />
                <input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Receipt no (C2-12), order no or date (YYYY-MM-DD)…"
                  autoFocus
                  className="w-full rounded-2xl border border-line bg-surface-2 py-2.5 pl-9 pr-3.5 text-sm focus:border-accent focus:outline-none"
                />
              </div>
              {searchError && <p className="text-sm text-danger-text">{searchError}</p>}
              <ul className="divide-y divide-line">
                {foundSales.map((s) => (
                  <li key={s.saleId}>
                    <button
                      type="button"
                      onClick={() => void selectSale(s.saleId)}
                      className="flex w-full items-center justify-between gap-3 rounded-xl px-2 py-2.5 text-left text-sm hover:bg-surface-2"
                    >
                      <span>
                        <span className="block font-medium text-fg">
                          Receipt {s.receiptNo}
                          {s.orderNo != null && <span className="font-normal text-fg-muted"> · order {s.orderNo}</span>}
                        </span>
                        <span className="block text-xs text-fg-muted">
                          {s.createdAt} · {s.cashierName ?? "—"} · {s.paymentMethod}
                        </span>
                      </span>
                      <span className="shrink-0 font-semibold text-fg">
                        {formatMinor(s.totalMinor, config.currency)}
                      </span>
                    </button>
                  </li>
                ))}
                {foundSales.length === 0 && !searchError && (
                  <p className="py-6 text-center text-sm text-fg-muted">No matching sales</p>
                )}
              </ul>
            </>
          )}

          {step === "pick" && sale && (
            <>
              <p className="text-xs text-fg-muted">
                {sale.createdAt}
                {sale.orderNo != null && ` · order ${sale.orderNo}`} · {sale.cashierName ?? "—"} · {sale.paymentMethod} ·{" "}
                {formatMinor(sale.totalMinor, config.currency)}
              </p>
              {earlierRefunds.length > 0 && (
                <div className="space-y-1.5 rounded-2xl border border-line p-3">
                  <p className="text-xs font-semibold text-fg-2">Earlier refunds on this sale</p>
                  {earlierRefunds.map((r) => (
                    <div key={r.id} className="flex items-center justify-between gap-2 text-xs">
                      <span className="text-fg-2">
                        {r.receiptNo} · {r.createdAt} · {formatMinor(r.totalRefundAmountMinor, config.currency)}
                      </span>
                      <span className="flex shrink-0 gap-1">
                        <button type="button" onClick={() => void printThermal(r)} title="Print" className="rounded-lg p-1.5 text-fg-muted hover:bg-surface-3 hover:text-fg-2">
                          <Printer className="h-4 w-4" />
                        </button>
                        <button type="button" onClick={() => void downloadPdf(r)} title="Download PDF" className="rounded-lg p-1.5 text-fg-muted hover:bg-surface-3 hover:text-fg-2">
                          <Download className="h-4 w-4" />
                        </button>
                      </span>
                    </div>
                  ))}
                  {printStatus && <p className="text-xs text-fg-muted">{printStatus}</p>}
                </div>
              )}
              <ul className="space-y-2.5">
                {sale.items.map((line) => (
                  <li key={line.saleItemId} className="rounded-2xl bg-surface-2 p-3">
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-sm font-medium text-fg">{line.itemName}</span>
                      <span className="text-xs text-fg-muted">
                        {formatMinor(line.priceAtSaleMinor, config.currency)} each
                      </span>
                    </div>
                    <div className="mt-1.5 flex items-center justify-between gap-2">
                      <span className="text-xs text-fg-muted">
                        {formatQty(line.qtyRefundable)} of {formatQty(line.qty)} refundable
                        {line.qtyAlreadyRefunded > 0 && ` (${formatQty(line.qtyAlreadyRefunded)} already refunded)`}
                      </span>
                      <input
                        type="number"
                        min={0}
                        max={line.qtyRefundable}
                        step="0.01"
                        value={qtyByLine[line.saleItemId] ?? 0}
                        onChange={(e) => setQty(line, Number(e.target.value) || 0)}
                        disabled={line.qtyRefundable === 0}
                        className="w-16 rounded-lg border border-line bg-surface px-2 py-1 text-right text-sm focus:border-accent focus:outline-none disabled:opacity-40"
                      />
                    </div>
                  </li>
                ))}
              </ul>

              <label className="block">
                <span className="mb-1 block text-xs font-medium text-fg-muted">Reason (optional)</span>
                <textarea
                  value={reason}
                  onChange={(e) => setReason(e.target.value)}
                  rows={2}
                  placeholder="Why is this being refunded?"
                  className="w-full resize-none rounded-2xl border border-line bg-surface-2 px-3.5 py-2.5 text-sm placeholder:text-fg-muted focus:border-accent focus:outline-none"
                />
              </label>

              <div className="flex items-center justify-between rounded-2xl bg-accent-soft px-3.5 py-2.5 text-sm font-semibold text-accent-text">
                <span>Total Refund</span>
                <span>{formatMinor(totalRefundMinor, config.currency)}</span>
              </div>

              {error && <p className="text-sm text-danger-text">{error}</p>}
            </>
          )}

          {step === "done" && refund && (
            <div className="space-y-2 rounded-2xl bg-success-soft p-4 text-center">
              <p className="text-sm font-semibold text-success-text">Refund {refund.receiptNo} recorded</p>
              <p className="text-2xl font-bold text-success-text">
                {formatMinor(refund.totalRefundAmountMinor, config.currency)}
              </p>
              <p className="text-xs text-success-text">Stock has been restored for the refunded quantities.</p>
              {printStatus && <p className="text-xs text-fg-muted">{printStatus}</p>}
            </div>
          )}
        </div>

        <div className="space-y-2 border-t border-line p-5 pt-3">
          {step === "pick" && (
            <div className="flex gap-2">
              <button
                type="button"
                onClick={() => setStep("search")}
                className="flex-1 rounded-2xl border border-line py-2.5 text-sm font-semibold text-fg-2 hover:bg-surface-2"
              >
                Back
              </button>
              <button
                type="button"
                onClick={() => void submit()}
                disabled={linesToRefund.length === 0 || isSubmitting}
                className="flex-1 rounded-2xl bg-accent py-2.5 text-sm font-semibold text-accent-ink shadow-soft hover:bg-accent-hover disabled:opacity-50"
              >
                {isSubmitting ? "Refunding…" : "Confirm Refund"}
              </button>
            </div>
          )}

          {step === "done" && (
            <>
              <div className="flex gap-2">
                <button
                  type="button"
                  onClick={() => void downloadPdf(refund)}
                  className="flex flex-1 items-center justify-center gap-1.5 rounded-2xl border border-line py-2.5 text-sm font-semibold text-fg-2 hover:bg-surface-2"
                >
                  <Download className="h-4 w-4" />
                  PDF
                </button>
                <button
                  type="button"
                  onClick={() => void printThermal(refund)}
                  className="flex flex-1 items-center justify-center gap-1.5 rounded-2xl border border-line py-2.5 text-sm font-semibold text-fg-2 hover:bg-surface-2"
                >
                  <Printer className="h-4 w-4" />
                  Print
                </button>
              </div>
              <button
                type="button"
                onClick={onClose}
                className="w-full rounded-2xl bg-accent py-2.5 text-sm font-semibold text-accent-ink shadow-soft hover:bg-accent-hover"
              >
                Done
              </button>
            </>
          )}
        </div>
      </div>
    </ModalOverlay>
  );
}
