import { spawnSync } from "node:child_process";

const { status } = spawnSync("bun", ["run", "test"], { stdio: "inherit" });
process.exit(status ?? 1);
