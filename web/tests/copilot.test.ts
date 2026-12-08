import { describe, expect, test } from 'bun:test';
import {
  allowancePercent,
  allowanceText,
  allowanceUnit,
  clientName,
  domainName,
  grouped,
  priceLabel,
  priceSentence,
  renews,
} from '../src/lib/copilot';
import type { CopilotModel, CopilotPlan } from '../src/lib/api';

const model = (id: string, prices: CopilotModel['prices'], multiplier: number | null = null): CopilotModel => ({
  id,
  name: id.toUpperCase(),
  vendor: null,
  prices,
  multiplier,
  window: null,
  max_output: null,
  vision: false,
  tools: true,
});

const plan = (allowance: CopilotPlan['allowance'], resets: string | null = '2027-01-01'): CopilotPlan => ({
  plan: 'individual_pro',
  api: 'https://api.individual.githubcopilot.com',
  allowance,
  resets,
});

describe('a Copilot plan', () => {
  test('groups its models as included, priced and not listed, each in the plan order', () => {
    const models = [
      model('sonnet', { input: 200, output: 1000, cache_read: 20 }),
      model('gpt-4.1', { input: 0, output: 0, cache_read: null }),
      model('old', null),
      model('haiku', { input: 100, output: 500, cache_read: null }),
      model('opus', null, 10),
      model('mini', null, 0),
    ];
    const groups = grouped(models);
    expect(groups.included.map((m) => m.id)).toEqual(['gpt-4.1', 'mini']);
    expect(groups.priced.map((m) => m.id)).toEqual(['sonnet', 'haiku']);
    expect(groups.multiplied.map((m) => m.id)).toEqual(['opus']);
    expect(groups.unpriced.map((m) => m.id)).toEqual(['old']);
  });

  test('tells each price per million tokens read and written, or in premium requests on older plans', () => {
    expect(priceLabel(model('a', { input: 200, output: 1000, cache_read: null }))).toBe('200 / 1,000');
    expect(priceLabel(model('a', { input: 0, output: 0, cache_read: null }))).toBe('0');
    expect(priceLabel(model('a', null))).toBe('');
    expect(priceLabel(model('a', null, 10))).toBe('10×');
    expect(priceLabel(model('a', null, 0.33))).toBe('0.33×');
    expect(priceLabel(model('a', null, 0))).toBe('0');
    expect(priceSentence(model('opus', null, 1))).toBe('OPUS: each request uses 1 premium request.');
    expect(priceSentence(model('opus', null, 10))).toBe('OPUS: each request uses 10 premium requests.');
    expect(priceSentence(model('mini', null, 0))).toContain('uses no premium requests');
    expect(priceSentence(model('sonnet', { input: 200, output: 1000, cache_read: null }))).toBe(
      'SONNET: 200 credits per million tokens read, 1,000 per million written.',
    );
    expect(priceSentence(model('mini', { input: 0, output: 0, cache_read: null }))).toContain('uses no credits');
  });

  test('tells what is used of the month, and when it renews', () => {
    const credits = plan({ unit: 'credits', entitlement: 20000, used: 16985, unlimited: false, overage: false });
    expect(allowanceText(credits)).toBe('16,985 of 20,000 used');
    expect(allowancePercent(credits)).toBeCloseTo(84.9, 1);
    expect(allowanceUnit(credits)).toBe('Credits this month');
    expect(renews(credits.resets)).toBe('renews on 1 January');

    const unlimited = plan({ unit: 'requests', entitlement: 0, used: 3, unlimited: true, overage: false }, null);
    expect(allowanceText(unlimited)).toBe('Unlimited');
    expect(allowancePercent(unlimited)).toBeNull();
    expect(allowanceUnit(unlimited)).toBe('Premium requests this month');
    expect(renews(unlimited.resets)).toBeNull();
    expect(allowanceText(plan(null))).toBeNull();
    expect(renews('soon')).toBeNull();
  });

  test('names who signed in and where', () => {
    expect(clientName('vs-code')).toBe("VS Code's Copilot");
    expect(clientName('kelpy')).toBe("Kelpy's GitHub app");
    expect(domainName('github.com')).toBe('GitHub.com');
    expect(domainName('acme.ghe.com')).toBe('acme.ghe.com');
  });
});
