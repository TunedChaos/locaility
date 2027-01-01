
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";

const line = "at cloud rates (not counted)";

test("ROI card shows the benchmark line", () => {
  const page = fs.readFileSync(new URL("../src/routes/+page.svelte", import.meta.url), "utf8");
  assert.ok(page.includes("benchmarks: {usage.benchmark_requests ?? 0} requests"));
  assert.ok(page.includes(line));
});

test("history savings card shows the benchmark line", () => {
  const page = fs.readFileSync(
    new URL("../src/lib/components/overview/HistorySection.svelte", import.meta.url),
    "utf8",
  );
  assert.ok(page.includes("benchmarks: {hist?.savings?.benchmark_requests ?? 0} requests"));
  assert.ok(page.includes(line));
});
