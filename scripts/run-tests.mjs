import { spawnSync } from "node:child_process";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const dryRun = args.includes("--dry-run");
const positional = args.filter((arg) => !arg.startsWith("--"));
const mode = positional[0] ?? "all";

const nodeBin = process.execPath;
const cargoBin = process.platform === "win32" ? "cargo.exe" : "cargo";

const STAGES = {
  typecheck: {
    name: "Frontend TypeCheck (vue-tsc)",
    command: nodeBin,
    args: [join(root, "node_modules", "vue-tsc", "bin", "vue-tsc.js"), "--noEmit"],
  },
  feUnit: {
    name: "Frontend Unit & Component (vitest)",
    command: nodeBin,
    args: [join(root, "node_modules", "vitest", "vitest.mjs"), "run"],
  },
  feLegacy: {
    name: "Frontend State Regression (legacy)",
    command: nodeBin,
    args: [join(root, "scripts", "state-management.test.cjs")],
  },
  rsUnit: {
    name: "Backend Unit & Guards (cargo test --lib)",
    command: cargoBin,
    args: ["test", "--manifest-path", join(root, "src-tauri", "Cargo.toml"), "--lib"],
  },
  rsIntegration: {
    name: "Backend Integration & Contracts (cargo test --test *)",
    command: cargoBin,
    args: ["test", "--manifest-path", join(root, "src-tauri", "Cargo.toml"), "--test", "*"],
  },
  feBuild: {
    name: "Frontend Production Build (vite build)",
    command: nodeBin,
    args: [join(root, "node_modules", "vite", "bin", "vite.js"), "build"],
  },
};

const PROFILES = {
  fe: [STAGES.feUnit, STAGES.feLegacy],
  fast: [STAGES.feUnit, STAGES.feLegacy, STAGES.rsUnit],
  integration: [STAGES.rsIntegration],
  all: [
    STAGES.typecheck,
    STAGES.feUnit,
    STAGES.feLegacy,
    STAGES.rsUnit,
    STAGES.rsIntegration,
    STAGES.feBuild,
  ],
};

if (!Object.prototype.hasOwnProperty.call(PROFILES, mode)) {
  console.error(`未知测试模式: ${mode}`);
  console.error(`用法: node scripts/run-tests.mjs [${Object.keys(PROFILES).join("|")}] [--dry-run]`);
  process.exit(2);
}

const selected = PROFILES[mode];

if (dryRun) {
  console.log(
    JSON.stringify(
      {
        mode,
        cwd: root,
        stages: selected.map((stage) => ({
          name: stage.name,
          command: stage.command,
          args: stage.args,
        })),
      },
      null,
      2,
    ),
  );
  process.exit(0);
}

function formatDuration(ms) {
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(2)}s`;
}

const results = [];
const totalStart = Date.now();
let failed = false;

for (const stage of selected) {
  console.log(`\n▶ ${stage.name}`);
  const startedAt = Date.now();
  const child = spawnSync(stage.command, stage.args, {
    cwd: root,
    stdio: "inherit",
    shell: false,
  });
  const elapsedMs = Date.now() - startedAt;
  const ok = !child.error && child.status === 0;
  if (child.error) {
    console.error(`启动阶段失败 (${stage.name}): ${child.error.message}`);
  }
  results.push({ name: stage.name, ok, elapsedMs });
  if (!ok) {
    failed = true;
    break;
  }
}

const totalElapsed = Date.now() - totalStart;
console.log("\n================ Test Summary ================");
for (const entry of results) {
  console.log(`${entry.ok ? "PASS" : "FAIL"}  ${entry.name} (${formatDuration(entry.elapsedMs)})`);
}
console.log(`TOTAL (${mode}): ${failed ? "FAILED" : "PASSED"} in ${formatDuration(totalElapsed)}`);
console.log("==============================================");

process.exit(failed ? 1 : 0);
