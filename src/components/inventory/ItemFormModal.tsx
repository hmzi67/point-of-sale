import { useEffect, useRef, useState } from "react";
import { ImagePlus, Plus } from "lucide-react";
import { useInventoryStore } from "../../store";
import { getCatalog, setItemCatalog, suggestShortCode, uploadItemImage } from "../../services/inventoryService";
import { useIsRestaurant } from "../../hooks/useAppConfig";
import { useModuleEnabled } from "../../hooks/useModules";
import { decimalToMinor, minorToDecimal } from "../../utils/format";
import { sellPriceMinor } from "../../utils/billingTotals";
import { readImageFile } from "../../utils/image";
import type { Catalog, Item, ItemInput } from "../../types";
import { ModalHeader } from "../ui/ModalCard";
import { ModalOverlay } from "../ui/ModalOverlay";
import { runAction } from "../../utils/runAction";

interface ItemFormModalProps {
  /** Omit to add a new item; pass an item to edit it. */
  item?: Item;
  onClose: () => void;
}

interface FormState {
  name: string;
  barcode: string;
  /** Short (2-4 digit) PLU-style code for keyboard-first billing. Empty
   * string means "not set" — same convention as `barcode`. */
  shortCode: string;
  /** Short blurb shown on the billing screen's item detail modal. */
  description: string;
  price: string;
  cost: string;
  stockQty: string;
  categoryId: number | null;
  lowStockThreshold: string;
  /** Filename already saved on disk (via `inventory_upload_image`), or `null`
   * if this item has no photo. Only ever set once an upload has completed —
   * never a pending/local-only value. */
  imagePath: string | null;
  /** "Sold by amount" — a loose/weighed item (channa, rice, dry fruits) a
   * cashier sells by typing a rupee amount rather than a quantity. */
  soldByAmount: boolean;
  /** Display unit for this item's quantity (e.g. "kg") — only meaningful
   * when `soldByAmount` is set. */
  unit: string;
  /** Counter this item's KOT token prints to — `null` means this item is
   * intentionally token-less (e.g. roti). */
  counterId: number | null;
  toppingCategoryId: number | null;
  /** "Buy N get M free" offer; both "" = none. `promoFreeItemId` null = this item. */
  promoBuy: string;
  promoFree: string;
  promoFreeItemId: number | null;
  /** Per-product discount percent; "" or "0" = none. */
  discountPercent: string;
  /** When stock can't be checked: sell (flag an oversell), sell only this counter's share, or don't sell. */
  whenUnchecked: "sell" | "share" | "refuse";
}

function toFormState(item?: Item): FormState {
  return {
    name: item?.name ?? "",
    barcode: item?.barcode ?? "",
    shortCode: item?.shortCode ?? "",
    description: item?.description ?? "",
    price: item ? String(minorToDecimal(item.priceMinor)) : "",
    cost: item ? String(minorToDecimal(item.costMinor)) : "",
    stockQty: item ? String(item.stockQty) : "0",
    categoryId: item?.categoryId ?? null,
    lowStockThreshold: item ? String(item.lowStockThreshold) : "5",
    imagePath: item?.imagePath ?? null,
    soldByAmount: item?.soldByAmount ?? false,
    unit: item?.unit ?? "",
    counterId: item?.counterId ?? null,
    toppingCategoryId: item?.toppingCategoryId ?? null,
    promoBuy: item?.promoBuyQty != null ? String(item.promoBuyQty) : "",
    promoFree: item?.promoFreeQty != null ? String(item.promoFreeQty) : "",
    promoFreeItemId: item?.promoFreeItemId ?? null,
    discountPercent: item && item.discountPercent > 0 ? String(item.discountPercent) : "",
    whenUnchecked: item?.onlineOnly ? "refuse" : item?.offlineQuota ? "share" : "sell",
  };
}

/** Add/edit form for one item, including inline "add a new category" and a
 * product photo. */
export function ItemFormModal({ item, onClose }: ItemFormModalProps) {
  const categories = useInventoryStore((state) => state.categories);
  const toppingGroups = categories.filter((category) => category.isTopping);
  const counters = useInventoryStore((state) => state.counters);
  const allItems = useInventoryStore((state) => state.items);
  const addItem = useInventoryStore((state) => state.addItem);
  const updateItem = useInventoryStore((state) => state.updateItem);
  const addCategory = useInventoryStore((state) => state.addCategory);
  const imageCache = useInventoryStore((state) => state.imageCache);
  const ensureImage = useInventoryStore((state) => state.ensureImage);
  // KOT tokens are a restaurant/tables workflow — hide the counter field
  // entirely for a client that doesn't have Tables enabled, same as
  // BillingPage hides the table picker.
  const tokensEnabled = useModuleEnabled("tables");
  const isRestaurant = useIsRestaurant();

  const [form, setForm] = useState<FormState>(() => toFormState(item));
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [subCategoryId, setSubCategoryId] = useState(item?.subCategoryId ?? null);
  const [manufacturerId, setManufacturerId] = useState(item?.manufacturerId ?? null);
  const [locationId, setLocationId] = useState(item?.locationId ?? null);
  const [isAddingCategory, setIsAddingCategory] = useState(false);
  const [newCategoryName, setNewCategoryName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [isSaving, setIsSaving] = useState(false);

  // The image the form currently shows — a freshly read local file's data URL
  // takes priority over whatever is cached for the item's stored filename, so
  // a just-picked photo previews instantly without waiting on a re-fetch.
  const [localPreview, setLocalPreview] = useState<string | null>(null);
  const [isUploadingImage, setIsUploadingImage] = useState(false);
  const [imageError, setImageError] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const isEditing = Boolean(item);
  const previewUrl = localPreview ?? (form.imagePath ? imageCache[form.imagePath] : undefined);

  useEffect(() => {
    if (item?.imagePath) ensureImage(item.imagePath);
  }, [item?.imagePath, ensureImage]);

  useEffect(() => {
    // The dropdowns are optional extras: without them the form still works.
    getCatalog().then(setCatalog).catch(() => setCatalog(null));
  }, []);

  // Auto-suggests the next unused short code for a brand-new item only — an
  // edit keeps whatever code (or lack of one) the item already has. Just a
  // starting point: the field below stays a plain text input the Owner/Admin
  // can freely override or clear before saving.
  useEffect(() => {
    if (item) return;
    suggestShortCode()
      .then((code) => {
        if (code) setForm((current) => (current.shortCode ? current : { ...current, shortCode: code }));
      })
      .catch(() => {
        /* best-effort suggestion — the field is still editable by hand */
      });
    // Only ever runs once, on mount, for the "add" form.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    // Barcode scanners send Enter after typing the code; outside a text
    // field that would otherwise submit or bubble unexpectedly.
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  const set = <K extends keyof FormState>(key: K, value: FormState[K]) =>
    setForm((current) => ({ ...current, [key]: value }));

  const submitNewCategory = async () => {
    if (!newCategoryName.trim()) return;
    try {
      const category = await addCategory(newCategoryName.trim());
      set("categoryId", category.id);
      setNewCategoryName("");
      setIsAddingCategory(false);
    } catch (e) {
      setError((e as Error).message);
    }
  };

  const handleImageSelected = async (file: File | undefined) => {
    if (!file) return;
    setImageError(null);

    try {
      const { base64, extension } = await readImageFile(file);
      // Preview immediately from the bytes already in hand — no need to wait
      // for the upload (or a later re-fetch) just to show what was picked.
      setLocalPreview(`data:image/${extension === "jpg" ? "jpeg" : extension};base64,${base64}`);

      setIsUploadingImage(true);
      const fileName = await uploadItemImage(base64, extension);
      set("imagePath", fileName);
    } catch (e) {
      setImageError((e as Error).message);
      setLocalPreview(null);
    } finally {
      setIsUploadingImage(false);
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  };

  const handleRemoveImage = () => {
    set("imagePath", null);
    setLocalPreview(null);
    setImageError(null);
  };

  const submit = async () => {
    setError(null);

    const price = Number(form.price);
    const cost = Number(form.cost || "0");
    const stockQty = Number(form.stockQty);
    const lowStockThreshold = Number(form.lowStockThreshold);

    if (!form.name.trim()) return setError("Item name is required.");
    if (!Number.isFinite(price) || price < 0) return setError("Enter a valid price.");
    if (!Number.isFinite(cost) || cost < 0) return setError("Enter a valid cost.");
    // A "sold by amount" item's stock is a fractional real-world quantity
    // (kg, ltr) — only a normal per-piece item is required to be whole.
    if (!Number.isFinite(stockQty) || stockQty < 0) return setError("Enter a valid stock quantity.");
    if (!form.soldByAmount && !Number.isInteger(stockQty)) {
      return setError("Stock quantity must be a whole number (or turn on \"Sold by amount\" for a weighed item).");
    }
    if (!Number.isInteger(lowStockThreshold) || lowStockThreshold < 0) {
      return setError("Low-stock threshold must be a whole number.");
    }
    const discountPercent = Number(form.discountPercent || "0");
    if (!Number.isFinite(discountPercent) || discountPercent < 0 || discountPercent > 100) {
      return setError("Discount must be between 0 and 100%.");
    }
    const shortCode = form.shortCode.trim();
    if (shortCode && (shortCode.length < 2 || shortCode.length > 4)) {
      return setError("Quick code must be 2-4 digits.");
    }

    const promoBuy = form.promoBuy.trim() === "" ? null : Number(form.promoBuy);
    const promoFree = form.promoFree.trim() === "" ? null : Number(form.promoFree);
    if ((promoBuy === null) !== (promoFree === null)) return setError("Fill in both the buy and free quantities of the offer, or clear both.");
    if (promoBuy !== null && promoFree !== null) {
      if (![promoBuy, promoFree].every((q) => Number.isInteger(q) && q > 0)) {
        return setError("Offer quantities must be whole numbers above 0.");
      }
    }
    const hasPromo = promoBuy !== null && !form.soldByAmount;

    const input: ItemInput = {
      name: form.name.trim(),
      barcode: form.barcode.trim() || null,
      shortCode: shortCode || null,
      description: form.description.trim() || null,
      priceMinor: decimalToMinor(price),
      costMinor: decimalToMinor(cost),
      stockQty,
      categoryId: form.categoryId,
      lowStockThreshold,
      imagePath: form.imagePath,
      soldByAmount: form.soldByAmount,
      unit: form.unit.trim() || null,
      counterId: form.counterId,
      toppingCategoryId: form.toppingCategoryId,
      promoBuyQty: hasPromo ? promoBuy : null,
      promoFreeQty: hasPromo ? promoFree : null,
      promoFreeItemId: hasPromo && form.promoFreeItemId !== item?.id ? form.promoFreeItemId : null,
      discountPercent,
      onlineOnly: form.whenUnchecked === "refuse",
      offlineQuota: form.whenUnchecked === "share",
      ...(item ? { originalStockQty: item.stockQty } : {}),
    };

    await runAction(setIsSaving, setError, async () => {
      const saved = item ? await updateItem(item.id, input) : await addItem(input);
      if (subCategoryId !== (item?.subCategoryId ?? null) || manufacturerId !== (item?.manufacturerId ?? null) || locationId !== (item?.locationId ?? null)) {
        await setItemCatalog(saved.id, subCategoryId, manufacturerId, locationId);
      }
      onClose();
    });
  };

  return (
    <ModalOverlay>
      <div className="w-full max-w-md overflow-hidden rounded-2xl border border-line bg-surface shadow-xl">
        <ModalHeader title={isEditing ? "Edit item" : "Add item"} onClose={onClose} className="bg-surface-2/50 px-5 py-5" />

        <form
          className="max-h-[75dvh] space-y-4 overflow-y-auto px-5 py-4"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          {error && <p className="rounded-xl bg-danger-soft px-3 py-2 text-sm text-danger-text">{error}</p>}

          <div>
            <span className="block text-xs font-medium text-fg-muted">Product image</span>
            <div className="mt-1 flex items-center gap-3">
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
                className="relative flex h-16 w-16 shrink-0 items-center justify-center overflow-hidden rounded-xl border border-dashed border-line-strong bg-surface-2 text-fg-muted hover:border-accent hover:text-accent-text"
              >
                {previewUrl ? (
                  <img src={previewUrl} alt="" className="h-full w-full object-cover" />
                ) : (
                  <ImagePlus className="h-5 w-5" />
                )}
                {isUploadingImage && (
                  <span className="absolute inset-0 flex items-center justify-center bg-surface/70 text-[10px] font-medium text-fg-2">
                    …
                  </span>
                )}
              </button>

              <div className="flex flex-col gap-1">
                <button
                  type="button"
                  onClick={() => fileInputRef.current?.click()}
                  className="text-left text-sm font-medium text-accent-text hover:text-accent-text"
                >
                  {previewUrl ? "Change photo" : "Upload photo"}
                </button>
                {previewUrl && (
                  <button
                    type="button"
                    onClick={handleRemoveImage}
                    className="text-left text-xs text-fg-muted hover:text-danger-text"
                  >
                    Remove photo
                  </button>
                )}
                <span className="text-xs text-fg-muted">JPG, PNG, WEBP or GIF, up to 5 MB</span>
              </div>

              <input
                ref={fileInputRef}
                type="file"
                accept="image/jpeg,image/png,image/webp,image/gif"
                className="hidden"
                onChange={(e) => void handleImageSelected(e.target.files?.[0])}
              />
            </div>
            {imageError && <p className="mt-1.5 text-xs text-danger-text">{imageError}</p>}
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-name">
              Name
            </label>
            <input
              id="item-name"
              value={form.name}
              onChange={(e) => set("name", e.target.value)}
              className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
              autoFocus
            />
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-barcode">
              SKU / Barcode
            </label>
            {/* A plain text input: scanners type the code and send Enter — no
                special hardware integration needed. */}
            <input
              id="item-barcode"
              value={form.barcode}
              onChange={(e) => set("barcode", e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") e.preventDefault();
              }}
              placeholder="Scan or type…"
              className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
            />
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-short-code">
              Quick code <span className="text-fg-muted">(optional — for keyboard billing)</span>
            </label>
            <input
              id="item-short-code"
              value={form.shortCode}
              onChange={(e) => set("shortCode", e.target.value.replace(/\D/g, "").slice(0, 4))}
              onKeyDown={(e) => {
                if (e.key === "Enter") e.preventDefault();
              }}
              inputMode="numeric"
              placeholder="e.g. 12"
              className="mt-1 w-full max-w-[8rem] rounded-xl border border-line-strong px-3 py-2 text-sm"
            />
            <p className="mt-1 text-[11px] text-fg-muted">
              2-4 digits. A cashier can type this straight into the billing screen instead of scanning a barcode.
            </p>
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-description">
              Description <span className="text-fg-muted">(optional)</span>
            </label>
            <textarea
              id="item-description"
              value={form.description}
              onChange={(e) => set("description", e.target.value)}
              rows={2}
              placeholder="A short blurb shown when a cashier taps this item on the billing screen…"
              className="mt-1 w-full resize-none rounded-xl border border-line-strong px-3 py-2 text-sm"
            />
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="item-price">
                Price
              </label>
              <input
                id="item-price"
                type="number"
                min="0"
                step="0.01"
                inputMode="decimal"
                value={form.price}
                onChange={(e) => set("price", e.target.value)}
                className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
              />
            </div>
            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="item-cost">
                Cost
              </label>
              <input
                id="item-cost"
                type="number"
                min="0"
                step="0.01"
                inputMode="decimal"
                value={form.cost}
                onChange={(e) => set("cost", e.target.value)}
                className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
              />
            </div>
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-discount">
              Discount %
            </label>
            <div className="mt-1 flex items-center gap-3">
              <input
                id="item-discount"
                type="number"
                min="0"
                max="100"
                step="0.01"
                inputMode="decimal"
                value={form.discountPercent}
                onChange={(e) => set("discountPercent", e.target.value)}
                placeholder="0"
                className="w-28 rounded-xl border border-line-strong px-3 py-2 text-sm"
              />
              <span className="text-xs text-fg-muted">
                {Number(form.discountPercent) > 0 && Number(form.price) > 0
                  ? `Sells at ${minorToDecimal(sellPriceMinor(decimalToMinor(Number(form.price)), Number(form.discountPercent)))} instead of ${form.price}`
                  : "Leave empty for no discount. Billing shows it as applied."}
              </span>
            </div>
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-unchecked">
              When a counter can't check stock (no Main Counter or internet)
            </label>
            <select
              id="item-unchecked"
              value={form.whenUnchecked}
              onChange={(e) => set("whenUnchecked", e.target.value as FormState["whenUnchecked"])}
              className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 pr-8 text-sm"
            >
              <option value="sell">Keep selling (an oversell is flagged afterwards)</option>
              <option value="share">Sell only this counter's share (never more than exists)</option>
              <option value="refuse">Don't sell until stock can be checked</option>
            </select>
            <span className="mt-1 block text-xs text-fg-muted">
              {form.whenUnchecked === "share"
                ? "With Wi-Fi sync, the Main Counter shares this item's stock out between the counters ahead of time; a cut-off counter sells only its share."
                : form.whenUnchecked === "refuse"
                  ? "For costly or one-off items (phones, gold)."
                  : "Best for everyday items: the customer has it in hand, so it exists."}
            </span>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div hidden={item?.isService}>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="item-stock">
                Stock qty
              </label>
              <input
                id="item-stock"
                type="number"
                min="0"
                step={form.soldByAmount ? "0.01" : "1"}
                inputMode="decimal"
                value={form.stockQty}
                onChange={(e) => set("stockQty", e.target.value)}
                className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
              />
            </div>
            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="item-threshold">
                Low-stock at
              </label>
              <input
                id="item-threshold"
                type="number"
                min="0"
                step="1"
                inputMode="numeric"
                value={form.lowStockThreshold}
                onChange={(e) => set("lowStockThreshold", e.target.value)}
                className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
              />
            </div>
          </div>

          <div className="rounded-xl border border-line p-3">
            <label className="flex items-center gap-2 text-sm font-medium text-fg-2">
              <input
                type="checkbox"
                checked={form.soldByAmount}
                onChange={(e) => set("soldByAmount", e.target.checked)}
                className="h-4 w-4 rounded border-line-strong text-accent-text focus:ring-accent"
              />
              Sold by amount
            </label>
            <p className="mt-1 text-xs text-fg-muted">
              For loose/weighed items (channa, rice, dry fruits) — on the billing screen, a cashier can type a rupee
              amount ("100 rupees worth") instead of a quantity, and the app works out how much that buys from this
              item's price.
            </p>
            {form.soldByAmount && (
              <div className="mt-2">
                <label className="block text-xs font-medium text-fg-muted" htmlFor="item-unit">
                  Unit
                </label>
                <input
                  id="item-unit"
                  value={form.unit}
                  onChange={(e) => set("unit", e.target.value)}
                  placeholder="e.g. kg"
                  className="mt-1 w-full max-w-[8rem] rounded-xl border border-line-strong px-3 py-2 text-sm"
                />
                <p className="mt-1 text-[11px] text-fg-muted">
                  Shown on the cart line and receipt, e.g. "0.77 kg". Optional.
                </p>
              </div>
            )}
          </div>

          <div>
            <label className="block text-xs font-medium text-fg-muted" htmlFor="item-category">
              Category
            </label>

            {isAddingCategory ? (
              <div className="mt-1 flex gap-2">
                <input
                  autoFocus
                  value={newCategoryName}
                  onChange={(e) => setNewCategoryName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void submitNewCategory();
                    }
                  }}
                  placeholder="New category name"
                  className="w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
                />
                <button
                  type="button"
                  onClick={() => void submitNewCategory()}
                  className="rounded-xl bg-accent px-3 py-2 text-sm font-medium text-accent-ink hover:bg-accent-hover"
                >
                  Add
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setIsAddingCategory(false);
                    setNewCategoryName("");
                  }}
                  className="rounded-xl px-3 py-2 text-sm text-fg-muted hover:bg-surface-3"
                >
                  Cancel
                </button>
              </div>
            ) : (
              <div className="mt-1 flex gap-2">
                <select
                  id="item-category"
                  value={form.categoryId ?? ""}
                  onChange={(e) => {
                    set("categoryId", e.target.value ? Number(e.target.value) : null);
                    setSubCategoryId(null);
                  }}
                  className="w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
                >
                  <option value="">Uncategorized</option>
                  {categories.map((category) => (
                    <option key={category.id} value={category.id}>
                      {category.name}
                    </option>
                  ))}
                </select>
                <button
                  type="button"
                  onClick={() => setIsAddingCategory(true)}
                  className="flex shrink-0 items-center gap-1 rounded-xl border border-line-strong px-3 py-2 text-sm text-fg-2 hover:bg-surface-2"
                >
                  <Plus className="h-4 w-4" />
                  New
                </button>
              </div>
            )}
          </div>

          {([
            ["Sub category", subCategoryId, setSubCategoryId, (catalog?.subCategories ?? []).filter((entry) => entry.categoryId === form.categoryId)],
            ["Manufacturer", manufacturerId, setManufacturerId, catalog?.manufacturers ?? []],
            ["Location", locationId, setLocationId, catalog?.locations ?? []],
          ] as const).map(([label, value, setValue, entries]) =>
            entries.length > 0 && (
              <div key={label}>
                <label className="block text-xs font-medium text-fg-muted">
                  {label} <span className="text-fg-muted">(optional)</span>
                  <select
                    value={value ?? ""}
                    onChange={(e) => setValue(e.target.value ? Number(e.target.value) : null)}
                    className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
                  >
                    <option value="">None</option>
                    {entries.map((entry) => (
                      <option key={entry.id} value={entry.id}>
                        {entry.name}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
            ),
          )}

          {!form.soldByAmount && (
            <div>
              <div className="flex items-center justify-between">
                <span className="block text-xs font-medium text-fg-muted">
                  Offer <span className="text-fg-muted">(optional)</span>
                </span>
                {(form.promoBuy || form.promoFree) && (
                  <button
                    type="button"
                    onClick={() => setForm((f) => ({ ...f, promoBuy: "", promoFree: "", promoFreeItemId: null }))}
                    className="text-xs font-medium text-accent-text hover:underline"
                  >
                    Remove offer
                  </button>
                )}
              </div>
              <div className="mt-1 flex flex-wrap items-center gap-2 text-sm text-fg-2">
                Buy
                <input
                  aria-label="Offer: buy quantity"
                  type="number"
                  min="1"
                  step="1"
                  value={form.promoBuy}
                  onChange={(e) => set("promoBuy", e.target.value)}
                  className="w-16 rounded-xl border border-line-strong px-2 py-2 text-sm"
                />
                get
                <input
                  aria-label="Offer: free quantity"
                  type="number"
                  min="1"
                  step="1"
                  value={form.promoFree}
                  onChange={(e) => set("promoFree", e.target.value)}
                  className="w-16 rounded-xl border border-line-strong px-2 py-2 text-sm"
                />
                free of
                <select
                  aria-label="Offer: free item"
                  value={form.promoFreeItemId ?? ""}
                  onChange={(e) => set("promoFreeItemId", e.target.value ? Number(e.target.value) : null)}
                  className="min-w-0 flex-1 rounded-xl border border-line-strong px-3 py-2 pr-8 text-sm"
                >
                  <option value="">the same item</option>
                  {allItems
                    .filter((i) => i.id !== item?.id && !i.soldByAmount && i.isActive)
                    .map((i) => (
                      <option key={i.id} value={i.id}>
                        {i.name}
                      </option>
                    ))}
                </select>
              </div>
              <p className="mt-1 text-xs text-fg-muted">
                Applied automatically on the billing screen, as an extra discount on the free items.
              </p>
            </div>
          )}

          {isRestaurant && toppingGroups.length > 0 && (
            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="item-toppings">
                Toppings <span className="text-fg-muted">(optional)</span>
              </label>
              <select
                id="item-toppings"
                value={form.toppingCategoryId ?? ""}
                onChange={(e) => set("toppingCategoryId", e.target.value ? Number(e.target.value) : null)}
                className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 pr-8 text-sm"
              >
                <option value="">No toppings</option>
                {toppingGroups.map((group) => (
                  <option key={group.id} value={group.id}>
                    {group.name}
                  </option>
                ))}
              </select>
              <p className="mt-1 text-xs text-fg-muted">
                Adding this item on the billing screen offers the toppings in this group.
              </p>
            </div>
          )}

          {tokensEnabled && (
            <div>
              <label className="block text-xs font-medium text-fg-muted" htmlFor="item-counter">
                Counter <span className="text-fg-muted">(optional — leave empty if this item doesn't need a token)</span>
              </label>
              <select
                id="item-counter"
                value={form.counterId ?? ""}
                onChange={(e) => set("counterId", e.target.value ? Number(e.target.value) : null)}
                className="mt-1 w-full rounded-xl border border-line-strong px-3 py-2 text-sm"
              >
                <option value="">No counter — never prints a token</option>
                {counters.map((counter) => (
                  <option key={counter.id} value={counter.id}>
                    {counter.name}
                  </option>
                ))}
              </select>
              <p className="mt-1 text-xs text-fg-muted">
                The kitchen/prep station this item's KOT token prints to when a cashier prints tokens for a table.
              </p>
            </div>
          )}

          <div className="flex justify-end gap-2 border-t border-line pt-4">
            <button
              type="button"
              onClick={onClose}
              className="rounded-xl px-3 py-1.5 text-sm font-medium text-fg-2 hover:bg-surface-3"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={isSaving || isUploadingImage}
              className="rounded-xl bg-accent px-4 py-1.5 text-sm font-medium text-accent-ink hover:bg-accent-hover disabled:opacity-50"
            >
              {isSaving ? "Saving…" : isUploadingImage ? "Uploading photo…" : isEditing ? "Save changes" : "Add item"}
            </button>
          </div>
        </form>
      </div>
    </ModalOverlay>
  );
}
