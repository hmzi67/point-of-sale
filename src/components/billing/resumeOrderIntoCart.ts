import { getCartItems } from "../../services/inventoryService";
import { resumeOrder } from "../../services/ordersService";
import { useBillingStore } from "../../store";
import type { Item, Order } from "../../types";
import { DEFAULT_PREP_MINUTES, isDeliveryOrder } from "../../utils/orderType";

/** Loads an open order into the billing cart for editing or payment, taking it
 * off hold first if it was held. Shared by Active Orders and the table pickers,
 * because a table's existing order is resumed, never doubled. */
export async function resumeOrderIntoCart(order: Order): Promise<Order> {
  const catalog = await getCartItems();
  const byId = new Map<number, Item>(catalog.map((i) => [i.id, i]));
  const updated = order.status === "held" ? await resumeOrder(order.id, order.version) : order;

  const store = useBillingStore.getState();
  const activeLines = updated.lines
    .filter((l) => l.status === "active" && l.saleId === null)
    .map((l) => ({ itemId: l.itemId, qty: l.qty, notes: l.notes }));
  store.loadParkedCart(activeLines, updated.discountMinor, (id) => byId.get(id), updated.discountPercent);
  store.setActiveOrder(updated.id, updated.version, updated.orderNo, {
    notes: updated.notes ?? "",
    prepMinutes: updated.estimatedPrepMinutes ?? DEFAULT_PREP_MINUTES,
  });
  store.setTableId(updated.tableId);
  store.setCustomerName(updated.customerName || "");
  store.setTaxExempt(updated.taxExempt);
  store.setServiceWaived(updated.serviceWaived);
  store.setOrderType(updated.orderType);
  store.setDeliveryDetails(
    isDeliveryOrder(updated.orderType)
      ? {
          deliveryRiderId: updated.deliveryRiderId,
          riderSource: updated.riderSource,
          deliveryRiderName: updated.deliveryRiderName,
          deliveryRiderPhone: updated.deliveryRiderPhone,
          deliveryPlatformId: updated.deliveryPlatformId,
          deliveryPlatformName: updated.deliveryPlatformName,
          customerPhone: updated.customerPhone,
          deliveryAddress: updated.deliveryAddress,
          deliveryChargeMinor: updated.deliveryChargeMinor,
          deliveryStatus: updated.deliveryStatus,
          platformOrderRef: updated.platformOrderRef,
        }
      : null,
  );
  return updated;
}
