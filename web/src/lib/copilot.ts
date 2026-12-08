// How a GitHub Copilot plan is told: its models' prices, its month's allowance, who signed in and where.

import type { CopilotClient, CopilotModel, CopilotPlan, CopilotPrices } from './api';

const numbers = new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 });

/** A number of credits or tokens, such as `16,985`. */
export const count = (value: number): string => numbers.format(value);

const free = (prices: CopilotPrices): boolean => prices.input === 0 && prices.output === 0;

/** Whether a model costs nothing: its prices are all zero, or its multiplier on a plan that counts premium requests. */
export const isIncluded = (model: CopilotModel): boolean =>
  model.prices !== null ? free(model.prices) : model.multiplier === 0;

/** On a plan billed in premium requests, how many a request to `model` uses, where it uses some. */
const multiplied = (model: CopilotModel): number | null =>
  model.prices === null && model.multiplier != null && model.multiplier > 0 ? model.multiplier : null;

/**
 * A model's price in the menu: `0` when included, `read / written` credits per million tokens, `10×` premium requests,
 * empty when not listed.
 */
export function priceLabel(model: CopilotModel): string {
  if (isIncluded(model)) {
    return '0';
  }
  if (model.prices !== null) {
    return `${count(model.prices.input)} / ${count(model.prices.output)}`;
  }
  const multiplier = multiplied(model);
  return multiplier === null ? '' : `${count(multiplier)}×`;
}

/**
 * The models in the menu's groups, each in the plan's order: included, priced in credits, in premium requests on the
 * plans that count those, and those whose price is not listed.
 */
export function grouped(models: CopilotModel[]): {
  included: CopilotModel[];
  priced: CopilotModel[];
  multiplied: CopilotModel[];
  unpriced: CopilotModel[];
} {
  return {
    included: models.filter(isIncluded),
    priced: models.filter((model) => model.prices !== null && !isIncluded(model)),
    multiplied: models.filter((model) => multiplied(model) !== null),
    unpriced: models.filter((model) => !isIncluded(model) && model.prices === null && multiplied(model) === null),
  };
}

/** What a model costs, as a sentence. */
export function priceSentence(model: CopilotModel): string {
  const { prices } = model;
  if (prices === null) {
    if (model.multiplier === 0) {
      return `${model.name} is included in the plan: it uses no premium requests.`;
    }
    const multiplier = multiplied(model);
    if (multiplier !== null) {
      return `${model.name}: each request uses ${count(multiplier)} premium ${multiplier === 1 ? 'request' : 'requests'}.`;
    }
    return `${model.name}: its price is not listed by the plan.`;
  }
  if (free(prices)) {
    return `${model.name} is included in the plan: it uses no credits.`;
  }
  return (
    `${model.name}: ${count(prices.input)} credits per million tokens read, ` +
    `${count(prices.output)} per million written.`
  );
}

/** The month's allowance, such as `16,985 of 20,000 used`; null when GitHub does not tell it. */
export function allowanceText(plan: CopilotPlan | null): string | null {
  const allowance = plan?.allowance;
  if (!allowance) {
    return null;
  }
  if (allowance.unlimited) {
    return 'Unlimited';
  }
  return `${count(allowance.used)} of ${count(allowance.entitlement)} used`;
}

/** How much of the allowance is used, from 0 to 100; null when unknown or unlimited. */
export function allowancePercent(plan: CopilotPlan | null): number | null {
  const allowance = plan?.allowance;
  if (!allowance || allowance.unlimited || allowance.entitlement <= 0) {
    return null;
  }
  return Math.min(100, Math.max(0, (allowance.used / allowance.entitlement) * 100));
}

/** What the allowance counts: credits, or premium requests on plans not billed by tokens. */
export const allowanceUnit = (plan: CopilotPlan | null): string =>
  plan?.allowance?.unit === 'requests' ? 'Premium requests this month' : 'Credits this month';

/** When the allowance starts again, such as `renews on 1 January`; null when GitHub does not tell. */
export function renews(date: string | null): string | null {
  if (!date || !/^\d{4}-\d{2}-\d{2}/.test(date)) {
    return null;
  }
  const day = new Date(`${date.slice(0, 10)}T00:00:00Z`);
  if (Number.isNaN(day.getTime())) {
    return null;
  }
  return `renews on ${day.toLocaleDateString('en-GB', { day: 'numeric', month: 'long', timeZone: 'UTC' })}`;
}

/** Who signed in to GitHub, as the setup names it. */
export const clientName = (client: CopilotClient | null): string =>
  client === 'vs-code' ? "VS Code's Copilot" : "Kelpy's GitHub app";

/** Where GitHub is, as the setup names it. */
export const domainName = (domain: string | null): string =>
  !domain || domain === 'github.com' ? 'GitHub.com' : domain;
