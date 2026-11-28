import { Gift, LayoutGrid } from "lucide-react";
import { categoryIcon } from "../../utils/categoryIcon";
import { ItemImage } from "./ItemImage";
import type { Category, Item } from "../../types";

interface CategoryPillsProps {
  categories: Category[];
  items: Item[];
  selectedCategoryId: number | null | "deals";
  onSelect: (categoryId: number | null | "deals") => void;
}

/** Compact category tabs pair an icon with the name and item count.
 * Icons are resolved from client-defined category names. */
export function CategoryPills({ categories, items, selectedCategoryId, onSelect }: CategoryPillsProps) {
  const countFor = (categoryId: number | null) =>
    categoryId === null ? items.length : items.filter((item) => item.categoryId === categoryId).length;

  const cardClass = (active: boolean) =>
    [
      "grid shrink-0 grid-cols-[auto_auto] items-center gap-x-3 gap-y-0.5 rounded-xl border px-4 py-2.5 min-w-36 transition-colors",
      active
        ? "border-accent/40 bg-accent-soft"
        : "border-line bg-surface hover:border-line-strong hover:bg-surface-2",
    ].join(" ");

  const badgeClass = (active: boolean) =>
    [
      "row-span-2 flex h-10 w-10 items-center justify-center rounded-lg transition-colors",
      active ? "bg-accent text-accent-ink" : "bg-surface-3 text-fg-muted",
    ].join(" ");

  return (
    <div className="flex gap-2 overflow-x-auto pt-0.5 pb-2 [&::-webkit-scrollbar]:h-1.5 [&::-webkit-scrollbar-thumb]:rounded-full [&::-webkit-scrollbar-thumb]:bg-line-strong [&::-webkit-scrollbar-track]:bg-transparent">
      <button type="button" aria-pressed={selectedCategoryId === null} onClick={() => onSelect(null)} className={cardClass(selectedCategoryId === null)}>
        <span className={badgeClass(selectedCategoryId === null)}>
          <LayoutGrid className="h-5 w-5" />
        </span>
        <span className={`text-left text-sm font-semibold ${selectedCategoryId === null ? "text-accent-text" : "text-fg-2"}`}>
          All products
        </span>
        <span className={selectedCategoryId === null ? "text-left text-xs text-accent-text" : "text-left text-xs text-fg-muted"}>
          {countFor(null)} items
        </span>
      </button>

      {items.some((item) => item.isDeal) && (
        <button type="button" aria-pressed={selectedCategoryId === "deals"} onClick={() => onSelect("deals")} className={cardClass(selectedCategoryId === "deals")}>
          <span className={badgeClass(selectedCategoryId === "deals")}>
            <Gift className="h-5 w-5" />
          </span>
          <span className={`text-left text-sm font-semibold ${selectedCategoryId === "deals" ? "text-accent-text" : "text-fg-2"}`}>Deals</span>
          <span className={selectedCategoryId === "deals" ? "text-left text-xs text-accent-text" : "text-left text-xs text-fg-muted"}>
            {items.filter((item) => item.isDeal).length} deals
          </span>
        </button>
      )}

      {categories.map((category) => {
        const active = selectedCategoryId === category.id;
        const Icon = categoryIcon(category.name);
        return (
          <button key={category.id} type="button" aria-pressed={active} onClick={() => onSelect(category.id)} className={cardClass(active)}>
            {category.imagePath ? (
              <ItemImage
                imagePath={category.imagePath}
                alt=""
                className={`row-span-2 h-10 w-10 rounded-lg ${active ? "ring-2 ring-accent" : ""}`}
                fallback={<Icon className="h-5 w-5" />}
              />
            ) : (
              <span className={badgeClass(active)}>
                <Icon className="h-5 w-5" />
              </span>
            )}
            <span className={`text-left text-sm font-semibold ${active ? "text-accent-text" : "text-fg-2"}`}>
              {category.name}
            </span>
            <span className={active ? "text-left text-xs text-accent-text" : "text-left text-xs text-fg-muted"}>
              {countFor(category.id)} items
            </span>
          </button>
        );
      })}
    </div>
  );
}
