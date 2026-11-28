import { useMemo, useState } from "react";
import { Banknote, X } from "lucide-react";
import { useAppConfig } from "../../hooks/useAppConfig";
import { useBillingStore } from "../../store";
import { decimalToMinor, formatMinor, formatQty } from "../../utils/format";
import { ModalOverlay } from "../ui/ModalOverlay";

/**
 * Amount entry for a `soldByAmount` cart line — opened by selecting the
 * line in the cart panel and pressing Enter (see `useFastBillingHotkeys`).
 * A cashier types the rupee amount a customer asked for ("100 rupees
 * worth") instead of a quantity, and this shows the computed quantity live
 * (amount ÷ item.price) before committing, so the cashier sees what
 * they're giving, not just a hidden calculation. Confirming SETS the
 * line's qty to that computed value — replacing whatever was there, not
 * adding to it (see `billingStore.addItemByAmount`). Reads `amountEntryItem`
 * from the billing store — see that field's doc comment for why it's there
 * rather than local state in the hook that opened it.
 */
export function ItemAmountEntryModal() {
  const { config } = useAppConfig();
  const item = useBillingStore((state) => state.amountEntryItem);
  const cancelAmountEntry = useBillingStore((state) => state.cancelAmountEntry);
  const addItemByAmount = useBillingStore((state) => state.addItemByAmount);

  const [amountText, setAmountText] = useState("");

  const amountMinor = useMemo(() => {
    const amount = Number(amountText);
    return Number.isFinite(amount) && amount > 0 ? decimalToMinor(amount) : 0;
  }, [amountText]);

  const computedQty = item && amountMinor > 0 ? amountMinor / item.sellPriceMinor : 0;

  if (!item) return null;

  const confirm = () => {
    if (amountMinor <= 0) return;
    addItemByAmount(item, amountMinor);
    setAmountText("");
    cancelAmountEntry();
  };

  const close = () => {
    setAmountText("");
    cancelAmountEntry();
  };

  return (
    <ModalOverlay>
      <div className="w-full max-w-sm overflow-hidden rounded-3xl bg-surface shadow-soft-lg">
        <div className="flex items-center justify-between border-b border-line px-5 py-3.5">
          <h3 className="flex items-center gap-2 text-sm font-semibold text-fg">
            <Banknote className="h-4 w-4 text-accent-text" />
            {item.name} — by amount
          </h3>
          <button type="button" onClick={close} className="rounded-full p-1 text-fg-muted hover:bg-surface-3 hover:text-fg-2">
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="space-y-3 px-5 pt-4">
          <p className="text-xs text-fg-muted">
            {formatMinor(item.sellPriceMinor, config.currency)} per {item.unit ?? "unit"}
          </p>

          <label className="block">
            <span className="mb-1 block text-xs font-medium text-fg-muted">Amount ({config.currency})</span>
            <input
              type="number"
              min="0"
              step="0.01"
              inputMode="decimal"
              value={amountText}
              onChange={(e) => setAmountText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  // Enter always closes the popup — commits the typed
                  // amount when there is one, otherwise just cancels
                  // (same as Esc/clicking outside) rather than leaving a
                  // cashier stuck on a dialog that silently did nothing.
                  if (amountMinor > 0) confirm();
                  else close();
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  close();
                }
              }}
              autoFocus
              placeholder="e.g. 100"
              className="w-full rounded-xl border border-line bg-surface-2 px-3.5 py-2.5 text-lg font-semibold focus:border-accent focus:outline-none"
            />
          </label>

          <div className="rounded-xl bg-accent-soft px-3.5 py-2.5 text-sm text-accent-text">
            {amountMinor > 0 ? (
              <>
                ≈ <span className="font-semibold">{formatQty(computedQty, item.unit)}</span>
                {computedQty > item.stockQty && (
                  <span className="mt-1 block text-xs text-danger-text">
                    Only {formatQty(item.stockQty, item.unit)} in stock — this will be capped.
                  </span>
                )}
              </>
            ) : (
              <span className="text-accent">Type an amount to see the quantity</span>
            )}
          </div>
        </div>

        <div className="flex gap-2 p-5 pt-4">
          <button
            type="button"
            onClick={close}
            className="flex-1 rounded-2xl bg-surface-3 py-3 text-sm font-semibold text-fg-2 hover:bg-surface-3"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={confirm}
            disabled={amountMinor <= 0}
            className="flex-1 rounded-2xl bg-accent py-3 text-sm font-semibold text-accent-ink shadow-soft hover:bg-accent-hover disabled:cursor-not-allowed disabled:opacity-50"
          >
            Add to Cart
          </button>
        </div>
      </div>
    </ModalOverlay>
  );
}
