import { useEffect, useState } from "react";
import { useBridge } from "../../api/bridge";
import { formatPercent } from "../../format";
import type { Machine, MetricPoint, MetricsSnapshot } from "../../types";
import type { DetailsPanel } from "../slots";

const WIDTH = 180;
const HEIGHT = 28;
const PAD = 2;

function sparklinePoints(points: MetricPoint[]): string {
  if (points.length === 0) return "";
  const clamp = (v: number) => Math.min(100, Math.max(0, Number.isFinite(v) ? v : 0));
  if (points.length === 1) {
    const y = HEIGHT - PAD - (clamp(points[0].value) / 100) * (HEIGHT - PAD * 2);
    return `0,${y.toFixed(1)} ${WIDTH},${y.toFixed(1)}`;
  }
  return points
    .map((pt, idx) => {
      const x = (idx / (points.length - 1)) * WIDTH;
      const y = HEIGHT - PAD - (clamp(pt.value) / 100) * (HEIGHT - PAD * 2);
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");
}

function Spark({ label, points }: { label: string; points: MetricPoint[] }) {
  const latest = points.at(-1);
  const poly = sparklinePoints(points);
  return (
    <div className="spark">
      <span className="spark-label">{label}</span>
      <span className="spark-value">{latest ? formatPercent(latest.value) : "—"}</span>
      <svg
        className="sparkline"
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={`${label} 15-minute utilization${latest ? ` ${formatPercent(latest.value)}` : ""}`}
      >
        {poly && <polyline points={poly} />}
      </svg>
    </div>
  );
}

function Telemetry({ machine }: { machine: Machine }) {
  return machine.powerState === "running" && <LiveMetrics key={machine.id} vmId={machine.id} />;
}

function LiveMetrics({ vmId }: { vmId: string }) {
  const bridge = useBridge();
  const [snapshot, setSnapshot] = useState<MetricsSnapshot | null>(null);

  useEffect(() => {
    let active = true;
    const unsubscribe = bridge.subscribe("telemetry", (next) => {
      if (active && next && next.vmId === vmId) setSnapshot(next);
    });
    bridge.watchVmMetrics(vmId).then(
      (cached) => {
        if (active && cached && cached.vmId === vmId) setSnapshot(cached);
      },
      () => {},
    );
    return () => {
      active = false;
      unsubscribe();
      void bridge.watchVmMetrics(null);
    };
  }, [bridge, vmId]);

  return (
    <>
      <div className="spark-grid" title="Last 15 minutes">
        <Spark label="CPU" points={snapshot?.metrics.cpu ?? []} />
        <Spark label="RAM" points={snapshot?.metrics.ram ?? []} />
        <Spark label="Disk" points={snapshot?.metrics.disk ?? []} />
      </div>
      {snapshot?.error && <p role="alert">{snapshot.error}</p>}
    </>
  );
}

const telemetry: DetailsPanel = { order: 50, zone: "live", Component: Telemetry };

export default telemetry;
