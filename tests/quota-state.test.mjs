import assert from "node:assert/strict";
import test from "node:test";
import { quotaDisplay } from "../src/quota-state.js";

test("Keeper balance facts retain amount, units and coverage without becoming bars", () => {
  const cases = [
    [{ metric: "credits", remaining: 0, displayLimit: "100" }, "0 / 100 积分"],
    [{ metric: "credits", remaining: null }, "—"],
    [{ metric: "usd", remaining: 12.5 }, "12.50 USD"],
    [{ metric: "usd", remaining: 0 }, "0.00 USD"],
    [{ metric: "times", remaining: 2 }, "2 次"],
    [{ metric: "percent", remaining: 18 }, "18%"],
    [{ metric: "under_one", remaining: 0 }, "已用不足 1%"],
    [{ metric: "unknown" }, "未知"],
    [{ metric: "unlimited" }, "无限"],
    [{ metric: "present" }, "有"],
  ];
  for (const [row, text] of cases)
    assert.deepEqual(quotaDisplay(row), { text, percent: null });
});

test("legacy quota fractions and used percentages remain distinct, including true zero", () => {
  assert.deepEqual(quotaDisplay({ remainingFraction: 0 }, 1), {
    text: "0.0%",
    percent: 0,
  });
  assert.deepEqual(quotaDisplay({ usedPercent: 25 }), {
    text: "75%",
    percent: 75,
  });
  assert.deepEqual(quotaDisplay({}), { text: "—", percent: null });
});
