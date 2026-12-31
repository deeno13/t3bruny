import { useBridge, useTopic } from "../api/bridge";
import { BILLING_URL, formatMoney } from "../format";

export function BillingSummaryStrip() {
  const bridge = useBridge();
  const billing = useTopic("billing");
  if (!billing) return null;

  const { estimate, quota } = billing;
  const currency = estimate.currency;
  const vmRatio = quota.maxVms > 0 ? Math.min(quota.activeVms / quota.maxVms, 1) : 0;
  const ramRatio = quota.maxRunningRamGb > 0 ? Math.min(quota.runningRamGb / quota.maxRunningRamGb, 1) : 0;
  const month = estimate.since
    ? `since ${new Date(estimate.since).toLocaleDateString(undefined, { month: "short", day: "numeric" })}`
    : "mo";

  return (
    <div className="summary-strip" aria-label="Usage and estimated spend">
      <div className="summary-spend">
        <span className="summary-value">
          Est. {formatMoney(estimate.today, currency)} today · {formatMoney(estimate.month, currency)} {month}
        </span>
        <button
          type="button"
          className="link summary-link"
          onClick={() => void bridge.openUrl(estimate.billingUrl || BILLING_URL)}
        >
          Billing
        </button>
      </div>
      {quota.show && (
        <div className="summary-quota" aria-label="Trial quota">
          <span className="quota-item">
            <span className="summary-value">
              {quota.activeVms}/{quota.maxVms} VMs
            </span>
            <meter
              className={vmRatio >= 1 ? "quota-meter full" : "quota-meter"}
              min={0}
              max={Math.max(quota.maxVms, 1)}
              value={Math.min(quota.activeVms, Math.max(quota.maxVms, 1))}
              aria-label="Active VMs quota"
            />
          </span>
          <span className="quota-item">
            <span className="summary-value">
              {quota.runningRamGb}/{quota.maxRunningRamGb} GB RAM
            </span>
            <meter
              className={ramRatio >= 1 ? "quota-meter full" : "quota-meter"}
              min={0}
              max={Math.max(quota.maxRunningRamGb, 1)}
              value={Math.min(quota.runningRamGb, Math.max(quota.maxRunningRamGb, 1))}
              aria-label="Running RAM quota"
            />
          </span>
        </div>
      )}
    </div>
  );
}
