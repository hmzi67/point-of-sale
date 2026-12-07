/**
 * `next`, but reusing each object from `prev` (matched by id) whose fields are
 * all unchanged, so memoized rows only re-render for records that really
 * changed. A field holding a new array/object reference counts as changed.
 */
export function keepUnchanged<T extends { id: number }>(prev: T[], next: T[]): T[] {
  const byId = new Map(prev.map((row) => [row.id, row]));
  return next.map((row) => {
    const old = byId.get(row.id);
    if (!old) return row;
    const keys = Object.keys(row) as (keyof T)[];
    const same = keys.length === Object.keys(old).length && keys.every((key) => old[key] === row[key]);
    return same ? old : row;
  });
}
