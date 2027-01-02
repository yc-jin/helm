'use strict';
// Preserve numeric amount lexemes before JS rounding. Percentages remain finite
// numbers, while money/count fields cross normalization as exact decimal text.
const AMOUNTS = new Set([
  'balance', 'balanceMicroCents', 'cashBalance', 'giftBalance', 'used', 'limit', 'remaining',
  'total_capacity_size', 'total_capacity_used', 'CycleTotalCapacity', 'CycleRemainCapacity', 'CycleFrozenCapacity',
  'total_units', 'used_units', 'remaining_units', 'available_units', 'CycleCapacitySize', 'CycleCapacityRemain',
  'CapacitySize', 'CapacityRemain', 'usedMicroCents', 'limitMicroCents',
  'monthlyCredits', 'monthlyCreditsGranted', 'purchasedCredits',
  'remainingCredits', 'remaining_credits', 'credits', 'totalCredits', 'total_credits',
  'usedCredits', 'used_credits', 'availableCredits', 'available_credits',
  'paygoCredits', 'paygo_credits', 'subscriptionCredits', 'subscription_credits',
  'planCredits', 'plan_credits', 'total_usage', 'balance_usd', 'allowance_usd',
  'limit_remaining', 'usage', 'usage_daily', 'usage_weekly', 'usage_monthly',
  'total_granted', 'total_used', 'total_available', 'top_up_credits', 'bonus_credits',
  'total_acus', 'remain', 'quota', 'used_quota', 'remain_quota', 'wallet_quota', 'subscription_quota'
]);
function quotaJSON(text) {
  return JSON.parse(text, (key, value, context) => typeof value === 'number' && AMOUNTS.has(key) ? context?.source ?? (Number.isSafeInteger(value) ? String(value) : null) : value);
}
module.exports = { quotaJSON };
