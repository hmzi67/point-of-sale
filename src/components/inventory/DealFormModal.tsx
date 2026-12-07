import { useEffect, useMemo, useState } from "react";
import { Gift, Plus, Trash2 } from "lucide-react";
import { getItems, listDeals, saveDeal } from "../../services/inventoryService";
import { useIsRestaurant } from "../../hooks/useAppConfig";
import { useInventoryStore } from "../../store";
import { sellPriceMinor } from "../../utils/billingTotals";
import { decimalToMinor, formatMinor, minorToDecimal } from "../../utils/format";
import { WEEKDAY_LABELS } from "../../utils/deals";
import { runAction } from "../../utils/runAction";
import type { Item } from "../../types";
import { Field, ModalCard, inputClass, primaryButtonClass, secondaryButtonClass } from "../ui/ModalCard";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { ItemFormModal } from "./ItemFormModal";

interface Line {
  itemId: number;
  qty: string;
}

/** Create or edit one deal: a name and price, and the inventory items it is
 * made of (picked from the list, or added there and then as a new item). */
export function DealFormModal({ dealId, currency, onClose, onSaved }: { dealId: number | null; currency: string; onClose: () => void; onSaved: (name: string) => void }) {
  const categories = useInventoryStore((state) => state.categories);
  const counters = useInventoryStore((state) => state.counters);
  const isRestaurant = useIsRestaurant();

  const [catalog, setCatalog] = useState<Item[]>([]);
  const [name, setName] = useState("");
  const [price, setPrice] = useState("");
  const [discount, setDiscount] = useState("");
  const [categoryId, setCategoryId] = useState<number | null>(null);
  const [counterId, setCounterId] = useState<number | null>(null);
  const [description, setDescription] = useState("");
  const [isActive, setIsActive] = useState(true);
  const [days, setDays] = useState(0);
  const [timeFrom, setTimeFrom] = useState("");
  const [timeTo, setTimeTo] = useState("");
  const [lines, setLines] = useState<Line[]>([]);
  const [search, setSearch] = useState("");
  const [isAddingItem, setIsAddingItem] = useState(false);
  const [isLoading, setIsLoading] = useState(true);
  const [isSaving, setIsSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadCatalog = () => getItems({}).then((items) => setCatalog(items.filter((item) => !item.isDeal)));

  useEffect(() => {
    void runAction(setIsLoading, setError, async () => {
      await loadCatalog();
      if (dealId === null) return;
      const deal = (await listDeals(true)).find((d) => d.id === dealId);
      if (!deal) throw new Error("This deal no longer exists.");
      setName(deal.name);
      setPrice(String(minorToDecimal(deal.priceMinor)));
      setDiscount(deal.discountPercent > 0 ? String(deal.discountPercent) : "");
      setCategoryId(deal.categoryId);
      setCounterId(deal.counterId);
      setDescription(deal.description ?? "");
      setIsActive(deal.isActive);
      setDays(deal.dealDays ?? 0);
      setTimeFrom(deal.dealTimeFrom ?? "");
      setTimeTo(deal.dealTimeTo ?? "");
      setLines(deal.components.map((c) => ({ itemId: c.itemId, qty: String(c.qty) })));
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dealId]);

  const byId = useMemo(() => new Map(catalog.map((item) => [item.id, item])), [catalog]);
  const matches = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return [];
    return catalog
      .filter((item) => !lines.some((l) => l.itemId === item.id))
      .filter((item) => item.name.toLowerCase().includes(q) || (item.barcode ?? "").includes(q))
      .slice(0, 8);
  }, [search, catalog, lines]);

  // What the parts would cost bought one by one — shown so the deal price can be judged.
  const partsMinor = lines.reduce((sum, l) => sum + (byId.get(l.itemId)?.sellPriceMinor ?? 0) * (Number(l.qty) || 0), 0);
  const priceMinor = decimalToMinor(Number(price) || 0);
  const finalMinor = sellPriceMinor(priceMinor, Number(discount) || 0);

  const addLine = (item: Item) => {
    setLines((current) => [...current, { itemId: item.id, qty: "1" }]);
    setSearch("");
  };

  const submit = async () => {
    setError(null);
    const priceValue = Number(price);
    const discountPercent = Number(discount || "0");
    if (!name.trim()) return setError("Give the deal a name.");
    if (!Number.isFinite(priceValue) || priceValue < 0) return setError("Enter a valid deal price.");
    if (!Number.isFinite(discountPercent) || discountPercent < 0 || discountPercent > 100) return setError("Discount must be between 0 and 100%.");
    if (lines.length === 0) return setError("Add at least one item to the deal.");
    if (!timeFrom !== !timeTo) return setError("Set both From and To, or leave both empty.");
    const components = lines.map((l) => ({ itemId: l.itemId, qty: Number(l.qty) }));
    if (components.some((c) => !Number.isFinite(c.qty) || c.qty <= 0)) return setError("Each item needs a quantity above zero.");

    await runAction(setIsSaving, setError, async () => {
      const saved = await saveDeal(dealId, {
        name: name.trim(),
        priceMinor: decimalToMinor(priceValue),
        categoryId,
        description: description.trim() || null,
        counterId,
        discountPercent,
        isActive,
        dealDays: days || null,
        dealTimeFrom: timeFrom || null,
        dealTimeTo: timeTo || null,
        components,
      });
      onSaved(saved.name);
    });
  };

  return (
    <>
      <ModalCard title={dealId === null ? "New deal" : "Edit deal"} subtitle="Several items sold together at one price" icon={Gift} width="lg" onClose={onClose}>
        {isLoading ? (
          <div role="status" aria-label="Loading" className="h-40 animate-pulse rounded-xl bg-surface-2" />
        ) : (
          <div className="space-y-4">
            {error && <p className="rounded-xl bg-danger-soft px-3 py-2 text-sm text-danger-text">{error}</p>}

            <div className="grid gap-3 sm:grid-cols-2">
              <Field label="Deal name" className="sm:col-span-2">
                <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="e.g. Family meal" className={inputClass} />
              </Field>
              <Field label="Deal price">
                <input type="number" min="0" step="0.01" inputMode="decimal" value={price} onChange={(e) => setPrice(e.target.value)} className={inputClass} />
              </Field>
              <Field label="Discount % (optional)">
                <input type="number" min="0" max="100" step="0.01" inputMode="decimal" value={discount} onChange={(e) => setDiscount(e.target.value)} placeholder="0" className={inputClass} />
              </Field>
              <Field label="Category (optional)">
                <select value={categoryId ?? ""} onChange={(e) => setCategoryId(e.target.value ? Number(e.target.value) : null)} className={`${inputClass} pr-8`}>
                  <option value="">No category (shows under Deals)</option>
                  {categories.filter((c) => !c.isTopping).map((c) => (
                    <option key={c.id} value={c.id}>{c.name}</option>
                  ))}
                </select>
              </Field>
              {isRestaurant && (
                <Field label="Kitchen counter (optional)">
                  <select value={counterId ?? ""} onChange={(e) => setCounterId(e.target.value ? Number(e.target.value) : null)} className={`${inputClass} pr-8`}>
                    <option value="">No kitchen token</option>
                    {counters.map((c) => (
                      <option key={c.id} value={c.id}>{c.name}</option>
                    ))}
                  </select>
                </Field>
              )}
              <Field label="Description (optional)" className="sm:col-span-2">
                <input value={description} onChange={(e) => setDescription(e.target.value)} className={inputClass} />
              </Field>
            </div>

            <section className="space-y-2">
              <h4 className="text-sm font-semibold text-fg">Available</h4>
              <div className="flex flex-wrap items-center gap-1.5">
                {WEEKDAY_LABELS.map((label, i) => (
                  <button
                    key={label}
                    type="button"
                    aria-pressed={(days & (1 << i)) !== 0}
                    onClick={() => setDays((d) => d ^ (1 << i))}
                    className={`rounded-lg border px-2.5 py-1 text-xs font-semibold ${(days & (1 << i)) !== 0 ? "border-accent bg-accent-soft text-accent-text" : "border-line bg-surface text-fg-muted hover:bg-surface-2"}`}
                  >
                    {label}
                  </button>
                ))}
                <input type="time" value={timeFrom} onChange={(e) => setTimeFrom(e.target.value)} aria-label="Available from" className="ml-2 rounded-lg border border-line-strong bg-surface px-2 py-1 text-sm" />
                <span className="text-xs text-fg-muted">to</span>
                <input type="time" value={timeTo} onChange={(e) => setTimeTo(e.target.value)} aria-label="Available until" className="rounded-lg border border-line-strong bg-surface px-2 py-1 text-sm" />
              </div>
              <p className="text-xs text-fg-muted">No days picked = every day. No times = all day.</p>
            </section>

            <section className="space-y-2">
              <div className="flex items-center justify-between gap-2">
                <h4 className="text-sm font-semibold text-fg">Items in this deal</h4>
                <button type="button" onClick={() => setIsAddingItem(true)} className="flex items-center gap-1 text-xs font-semibold text-accent-text hover:underline">
                  <Plus className="h-3.5 w-3.5" />
                  New item
                </button>
              </div>
              <div className="relative">
                <input
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && matches[0]) {
                      e.preventDefault();
                      addLine(matches[0]);
                    }
                  }}
                  placeholder="Search inventory to add an item…"
                  aria-label="Search inventory to add an item"
                  className={inputClass}
                />
                {matches.length > 0 && (
                  <ul className="absolute inset-x-0 top-full z-10 mt-1 max-h-60 overflow-y-auto rounded-xl border border-line bg-surface p-1 shadow-soft-lg">
                    {matches.map((item) => (
                      <li key={item.id}>
                        <button type="button" onClick={() => addLine(item)} className="flex w-full items-center justify-between gap-2 rounded-lg px-3 py-2 text-left text-sm hover:bg-surface-2">
                          <span className="truncate text-fg">{item.name}</span>
                          <span className="shrink-0 text-xs text-fg-muted">{formatMinor(item.sellPriceMinor, currency)}</span>
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
              </div>

              {lines.length === 0 ? (
                <p className="rounded-xl border border-dashed border-line px-3 py-4 text-center text-xs text-fg-muted">No items yet. Search above, or add a new item.</p>
              ) : (
                <ul className="divide-y divide-line rounded-xl border border-line">
                  {lines.map((line, index) => {
                    const item = byId.get(line.itemId);
                    return (
                      <li key={line.itemId} className="flex items-center gap-3 px-3 py-2">
                        <span className="min-w-0 flex-1 truncate text-sm text-fg">{item?.name ?? `Item ${line.itemId}`}</span>
                        <input
                          type="number"
                          min="0.01"
                          step={item?.soldByAmount ? "0.01" : "1"}
                          inputMode="decimal"
                          value={line.qty}
                          onChange={(e) => setLines((current) => current.map((l, i) => (i === index ? { ...l, qty: e.target.value } : l)))}
                          aria-label={`Quantity of ${item?.name ?? "item"}`}
                          className="w-20 rounded-lg border border-line-strong bg-surface px-2 py-1.5 text-right text-sm"
                        />
                        {item?.unit && <span className="text-xs text-fg-muted">{item.unit}</span>}
                        <button type="button" onClick={() => setLines((current) => current.filter((_, i) => i !== index))} aria-label={`Remove ${item?.name ?? "item"}`} className="rounded-lg p-1.5 text-fg-faint hover:bg-danger-soft hover:text-danger-text">
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      </li>
                    );
                  })}
                </ul>
              )}
              {lines.length > 0 && (
                <p className="text-xs text-fg-muted">
                  Bought separately: {formatMinor(Math.round(partsMinor), currency)} · Deal sells at {formatMinor(finalMinor, currency)}
                  {partsMinor > finalMinor ? ` (saves ${formatMinor(Math.round(partsMinor) - finalMinor, currency)})` : ""}
                </p>
              )}
            </section>

            <div className="flex items-center justify-between gap-3 border-t border-line pt-4">
              <label className="flex items-center gap-2 text-sm text-fg-2">
                <ToggleSwitch checked={isActive} onChange={setIsActive} label="Deal is on sale" />
                On sale
              </label>
              <div className="flex gap-2">
                <button type="button" onClick={onClose} className={secondaryButtonClass}>Cancel</button>
                <button type="button" onClick={() => void submit()} disabled={isSaving} className={primaryButtonClass}>
                  {isSaving ? "Saving…" : "Save deal"}
                </button>
              </div>
            </div>
          </div>
        )}
      </ModalCard>
      {isAddingItem && (
        <ItemFormModal
          onClose={() => {
            setIsAddingItem(false);
            void loadCatalog();
          }}
        />
      )}
    </>
  );
}
