import { useEffect, useState } from "react";
import { useBridge } from "../../api/bridge";
import { formatPercent } from "../../format";
import type { MetricPoint, MetricsSnapshot } from "../../types";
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

function SparkRow({ label, points }: { label: string; points: MetricPoint[] }) {
  const latest = points.at(-1);
  const poly = sparklinePoints(points);
  return (
    <div className="spark-row">
      <span className="spark-label">{label}</span>
      <svg
        className="sparkline"
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={`${label} 15-minute utilization${latest ? ` ${formatPercent(latest.value)}` : ""}`}
      >
        {poly && <polyline points={poly} />}
      </svg>
      <span className="spark-value">{latest ? formatPercent(latest.value) : "—"}</span>
    </div>
  );
}

function Telemetry({ machine }: { machine: { id: string; powerState: string } }) {
  const bridge = useBridge();
  const [snapshot, setSnapshot] = useState<MetricsSnapshot | null>(null);

  useEffect(() => {
    let active = true;
    setSnapshot(null);
    const unsubscribe = bridge.subscribe("telemetry", (next) => {
      if (active && next && next.vmId === machine.id) setSnapshot(next);
    });
    bridge.watchVmMetrics(machine.id).then(
      (cached) => {
        if (active && cached && cached.vmId === machine.id) setSnapshot(cached);
      },
      () => {},
    );
    return () => {
      active = false;
      unsubscribe();
      void bridge.watchVmMetrics(null);
    };
  }, [bridge, machine.id]);

  const cpu = snapshot?.metrics.cpu ?? [];
  const ram = snapshot?.metrics.ram ?? [];
  const disk = snapshot?.metrics.disk ?? [];
  const hasAny = cpu.length > 0 || ram.length > 0 || disk.length > 0;

  return (
    <div className="panel">
      <div className="panel-header">
        <h2>Telemetry</h2>
        <span className="panel-meta">15m</span>
      </div>
      {snapshot?.error && <p role="alert">{snapshot.error}</p>}
      {hasAny ? (
        <div className="spark-grid">
          <SparkRow label="CPU" points={cpu} />
          <SparkRow label="RAM" points={ram} />
          <SparkRow label="Disk" points={disk} />
        </div>
      ) : (
        <p className="panel-empty">
          {machine.powerState === "paused" ? "Paused — no live metrics" : "Waiting for metrics…"}
        </p>
      )}
    </div>
  );
}

const telemetry: DetailsPanel = { order: 10, Component: Telemetry };

export default telemetry;
