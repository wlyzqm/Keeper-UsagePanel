// Keeper's scalar quota facts do not describe a remaining-percentage window.
const legacyPercent = (row) => {
  const fraction = row.remainingFraction;
  const used = row.usedPercent;
  const value =
    typeof fraction === "number"
      ? fraction * 100
      : typeof used === "number"
        ? 100 - used
        : null;
  return Number.isFinite(value) ? Math.max(0, Math.min(100, value)) : null;
};

const units = {
  credits: " 积分",
  times: " 次",
  requests: " 次",
  usd: " USD",
  percent: "%",
};
const facts = {
  present: "有",
  unknown: "未知",
  unlimited: "无限",
  under_one: "已用不足 1%",
};

export function quotaDisplay(row, percentDigits = 0) {
  const metric = row.metric;
  if (Object.hasOwn(facts, metric))
    return { text: facts[metric], percent: null };
  const unit = Object.hasOwn(units, metric) ? units[metric] : null;
  if (unit === null) {
    const percent = legacyPercent(row);
    if (percent !== null)
      return { text: `${percent.toFixed(percentDigits)}%`, percent };
  }
  const amount = row.remaining;
  if (!Number.isFinite(amount)) return { text: "—", percent: null };
  const value = amount.toLocaleString(
    "en-US",
    metric === "usd"
      ? { minimumFractionDigits: 2, maximumFractionDigits: 2 }
      : { maximumFractionDigits: 6 },
  );
  const limit = typeof row.displayLimit === "string" && row.displayLimit.trim();
  return {
    text: `${value}${limit ? ` / ${limit}` : ""}${unit ?? ""}`,
    percent: null,
  };
}
