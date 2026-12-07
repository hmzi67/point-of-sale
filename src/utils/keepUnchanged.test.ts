import { describe, expect, it } from "vitest";
import { keepUnchanged } from "./keepUnchanged";

describe("keepUnchanged", () => {
  it("reuses unchanged rows and takes changed or new ones", () => {
    const a = { id: 1, stock: 5 };
    const b = { id: 2, stock: 3 };
    const result = keepUnchanged([a, b], [{ id: 1, stock: 5 }, { id: 2, stock: 2 }, { id: 3, stock: 1 }]);
    expect(result[0]).toBe(a);
    expect(result[1]).not.toBe(b);
    expect(result[1].stock).toBe(2);
    expect(result[2]).toEqual({ id: 3, stock: 1 });
  });
});
