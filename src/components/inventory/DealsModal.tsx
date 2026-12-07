import { useEffect, useState } from "react";
import { Gift, Pencil, Plus, Trash2 } from "lucide-react";
import { listDeals } from "../../services/inventoryService";
import { useInventoryStore } from "../../store";
import { dealHours, dealSummary } from "../../utils/deals";
import { formatMinor } from "../../utils/format";
import { runAction } from "../../utils/runAction";
import type { Deal } from "../../types";
import { ConfirmDialog } from "../ui/ConfirmDialog";
import { ModalCard, primaryButtonClass } from "../ui/ModalCard";
import { DealFormModal } from "./DealFormModal";

/** Every deal, with New / Edit / Delete. A deal is sold from Billing's
 * "Deals" filter (or its own category). */
export function DealsModal({ currency, onClose, onChanged }: { currency: string; onClose: () => void; onChanged: () => void }) {
  const deleteItem = useInventoryStore((state) => state.deleteItem);
  const [deals, setDeals] = useState<Deal[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [editing, setEditing] = useState<number | "new" | null>(null);
  const [deleting, setDeleting] = useState<Deal | null>(null);
  const [isDeleting, setIsDeleting] = useState(false);

  const reload = () => runAction(setIsLoading, setError, async () => setDeals(await listDeals(true)));
  useEffect(() => void reload(), []);

  return (
    <>
      <ModalCard title="Deals" subtitle="Bundles of items sold at one price" icon={Gift} width="lg" onClose={onClose}>
        <div className="space-y-3">
          <div className="flex justify-end">
            <button type="button" onClick={() => setEditing("new")} className={`flex items-center gap-1.5 ${primaryButtonClass}`}>
              <Plus className="h-4 w-4" />
              New deal
            </button>
          </div>
          {error && <p className="rounded-xl bg-danger-soft px-3 py-2 text-sm text-danger-text">{error}</p>}
          {notice && <p className="rounded-xl bg-success-soft px-3 py-2 text-sm text-success-text">{notice}</p>}
          {isLoading && deals.length === 0 ? (
            <div role="status" aria-label="Loading deals" className="h-32 animate-pulse rounded-xl bg-surface-2" />
          ) : deals.length === 0 ? (
            <p className="rounded-xl border border-dashed border-line px-3 py-8 text-center text-sm text-fg-muted">No deals yet. Create one to sell several items together.</p>
          ) : (
            <ul className="divide-y divide-line rounded-xl border border-line">
              {deals.map((deal) => (
                <li key={deal.id} className="flex items-center gap-3 px-3 py-2.5">
                  <div className="min-w-0 flex-1">
                    <p className="flex items-center gap-2 text-sm font-semibold text-fg">
                      <span className="truncate">{deal.name}</span>
                      {!deal.isActive && <span className="rounded bg-surface-3 px-1.5 py-px text-[10px] font-medium text-fg-muted">Off sale</span>}
                      {deal.discountPercent > 0 && <span className="rounded bg-danger-soft px-1.5 py-px text-[10px] font-semibold text-danger-text">-{deal.discountPercent}%</span>}
                    </p>
                    <p className="truncate text-xs text-fg-muted">{dealSummary(deal)}</p>
                    {dealHours(deal) && <p className="truncate text-xs text-accent-text">{dealHours(deal)}</p>}
                  </div>
                  <span className="shrink-0 text-sm font-semibold tabular-nums text-fg">{formatMinor(deal.sellPriceMinor, currency)}</span>
                  <button type="button" onClick={() => setEditing(deal.id)} aria-label={`Edit ${deal.name}`} className="rounded-lg p-1.5 text-fg-muted hover:bg-surface-2">
                    <Pencil className="h-4 w-4" />
                  </button>
                  <button type="button" onClick={() => setDeleting(deal)} aria-label={`Delete ${deal.name}`} className="rounded-lg p-1.5 text-fg-faint hover:bg-danger-soft hover:text-danger-text">
                    <Trash2 className="h-4 w-4" />
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      </ModalCard>

      {editing !== null && (
        <DealFormModal
          dealId={editing === "new" ? null : editing}
          currency={currency}
          onClose={() => setEditing(null)}
          onSaved={(name) => {
            setEditing(null);
            setNotice(`Saved ${name}.`);
            void reload();
            onChanged();
          }}
        />
      )}

      {deleting && (
        <ConfirmDialog
          title={`Delete ${deleting.name}?`}
          message="A deal that has been sold is archived instead, so past reports stay accurate. Its items stay in inventory."
          confirmLabel="Delete"
          isDangerous
          isBusy={isDeleting}
          onCancel={() => setDeleting(null)}
          onConfirm={() =>
            void runAction(setIsDeleting, setError, async () => {
              const outcome = await deleteItem(deleting.id);
              setNotice(outcome === "archived" ? `${deleting.name} was archived (it has sales).` : `Deleted ${deleting.name}.`);
              setDeleting(null);
              await reload();
              onChanged();
            })
          }
        />
      )}
    </>
  );
}
