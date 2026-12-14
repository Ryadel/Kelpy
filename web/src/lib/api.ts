import { checkConnection, connection } from './connection.svelte';
import { distrust, forgetSession, identify, loadSession, saveSession, type StoredSession } from './session';

/** What the runtime reports about itself through `/api/status`. */
export interface RuntimeStatus {
  version: string;
  pid: number;
  home: string;
  /** Unix time, in seconds. */
  started_at: number;
  /** The account Kelpy and its actions run as, such as `jsmith (not elevated)`. */
  account: string;
  /** Without administrator rights, what fails and how to have them. */
  account_limits: string | null;
}

/** What Kelpy may do on the system: only answer, look, or also change it. */
export type Access = 'none' | 'read_only' | 'full';
/** When Kelpy asks before acting. */
export type Approval = 'ask' | 'plan' | 'auto';

/** How a conversation's answers are written and what they may do. */
export interface Modes {
  /** Answers explain each step in plain words, instead of staying concise. */
  explanations: boolean;
  access: Access;
  approval: Approval;
}

export interface Session extends Modes {
  id: number;
  title: string;
  created_at: number;
  updated_at: number;
  /** Raised by every change of the conversation: of two copies, the higher is the newer. */
  revision: number;
  /** The kinds of risk approved for every command of the conversation ("Always approve"), oldest first. */
  always_approved?: AlwaysApproved[];
  /** In the list read: whether an action of the conversation waits for approval. Events keep it current. */
  waiting?: boolean;
  /** For a conversation of a minion's client, the client, as `claude-code/2.1 at 192.0.2.7`: kept when renamed. */
  minion?: string;
}

/**
 * A kind of risk the administrator approved once for every command of a conversation: such commands run without
 * asking, in Auto with System access Full, until it is revoked.
 */
export interface AlwaysApproved {
  /** The kind, such as `deletes` or `secret_file`. */
  risk: string;
  /** What it allows, in words. */
  label: string;
  /** Unix time, in seconds. */
  approved_at: number;
  /** How many commands ran without asking because of it. */
  ran: number;
}

export type ActionState = 'waiting' | 'running' | 'done' | 'failed' | 'denied' | 'uncertain';

/**
 * What Kelpy did on the system, or was asked to: an entry of the Command log. A call of the model in an answer, or
 * an operation the administrator asked for, such as putting a file back.
 */
export interface Action {
  id: number;
  session_id: number;
  /** The answer whose model called it; null for an operation the administrator asked for. */
  message_id: number | null;
  /** The model's step in the answer: the actions of one step were asked for together. */
  step: number;
  /** Where in the answer's text it was asked for, in UTF-8 bytes. */
  position: number;
  tool: string;
  /** Why the model asked for it. */
  reason: string;
  /** What it does, in one line. */
  summary: string;
  /** The commands it runs, one per line; null for an action that is not a command. */
  command: string | null;
  state: ActionState;
  exit_code: number | null;
  output: string;
  error: string | null;
  created_at: number;
  duration_ms: number | null;
  /** When it started running, Unix time in seconds. */
  started_at: number | null;
  /** The change it makes to the system; null for an action that does not change it. */
  change: Change | null;
  /** What a change is doing while it runs, such as "writing the file". */
  phase: string | null;
  /** The plan it proposes, for a plan. */
  plan: Plan | null;
  /** The plan, and the step of it, this action carries out. */
  plan_step: { plan_id: number; step: number } | null;
  /** Why a command the model wrote asks even in Auto, if it does. */
  risk?: string;
  /** The kind of that risk, such as `deletes`: what "Always approve" approves. */
  risk_kind?: string;
  /**
   * What "Always approve" had to do with it: `approved` with it, the later commands of its kind of risk then run
   * without asking; `ran` without asking because the conversation always approves its kind of risk.
   */
  always?: 'approved' | 'ran' | 'trusted';
}

/** A change to the system, as its card shows it before it runs. */
export interface Change {
  /** What changes: a file's unified diff, the packages installed (+) and removed (-), a service's state. */
  diff: string;
  /** What Kelpy checks and how the change is undone, one line each. */
  notes: string[];
  /** Why it waits for approval in every Approval mode, if it does. */
  floor: string | null;
  /** The file it changes. */
  path?: string;
  /** Where the version of the file before the change was saved, once it ran. */
  backup?: string;
}

/** Changes the model proposes, approved together. */
export interface Plan {
  goal: string;
  steps: PlanStep[];
}

export interface PlanStep {
  tool: string;
  summary: string;
  /** The commands it runs, or the lines of the file it changes. */
  detail: string | null;
  /** Why it would ask outside the plan: approved with it, and marked. */
  floor: string | null;
}

/** What an operation of the administrator would do, or did. Running a preview takes its `fingerprint` back: it
 * runs only while the file is as shown. */
export type Operated =
  | { outcome: 'preview'; summary: string; change: Change; fingerprint: string }
  | { outcome: 'done'; action: Action };

/** The body of an operation: shown without a fingerprint, run with the one its preview gave. */
const operation = (fingerprint: string | null) =>
  JSON.stringify(fingerprint === null ? { preview: true } : { fingerprint });

/** A difference between what Kelpy left on the server and what is there: changed outside Kelpy. */
export interface Difference {
  id: number;
  kind: 'file' | 'service' | 'package';
  subject: string;
  expected: string;
  found: string;
  /** For a file whose content may be shown, what changed. */
  diff: string | null;
  found_at: number;
  recorded_at: number;
  /** Kelpy kept the file's content, and can put it back. */
  can_put_back: boolean;
}

export type MessageStatus = 'complete' | 'streaming' | 'interrupted' | 'failed' | 'refused';

export interface Message {
  id: number;
  session_id: number;
  role: 'user' | 'assistant';
  content: string;
  status: MessageStatus;
  model: string | null;
  created_at: number;
  /** For an answer, what it did on the system, in order. */
  actions: Action[];
  /** For an answer that ended short (failed, interrupted, declined), why. */
  ending?: string;
}

export interface Conversation {
  messages: Message[];
  /** The operations the administrator asked for: in the Command log, not in answers. */
  administrator_actions: Action[];
  /** An answer is being written: it keeps going on the server even with no page open. */
  running: boolean;
  /** The messages waiting for the answer being written, oldest first. */
  queued: QueuedMessage[];
  /** The last message summarised for the model: the model reads a summary of it and those before. */
  summarised_through: number | null;
}

export type ProviderKind = 'anthropic' | 'chatgpt' | 'copilot' | 'openai' | 'ollama' | 'openai-compatible';

export interface ProviderConfig {
  kind: ProviderKind;
  model: string;
  base_url?: string;
  /** The service chosen in the setup, such as `groq`. */
  service?: string;
}

/** How a service is paid for: a ChatGPT plan, a GitHub Copilot plan, a free tier, an API key, or a local model. */
export type Way = 'plan' | 'copilot' | 'free' | 'key' | 'local';

export interface Service {
  id: string;
  name: string;
  way: Way;
  kind: ProviderKind;
  /** The API address, when the kind has no default or the service uses another one. */
  base_url: string | null;
  description: string;
  key_page: string | null;
  steps: string[];
  /** Suggested models, the first one preselected. */
  models: string[];
}

export interface KindInfo {
  id: ProviderKind;
  default_model: string | null;
  default_base_url: string | null;
  key_variable: string | null;
  /** Whether an API key can be entered. */
  accepts_key: boolean;
  requires_key: boolean;
  /** The credential comes from signing in (a ChatGPT or Copilot plan) instead of an API key. */
  signs_in: boolean;
  key_in_environment: boolean;
}

export interface ProviderInfo {
  configured: ProviderConfig | null;
  /** Where the key in use comes from; `null` when no provider is configured. */
  key: 'session' | 'environment' | 'missing' | null;
  /** What answers still need: sign-ins and keys entered here last only until Kelpy stops. */
  needs: 'sign_in' | 'key' | null;
  kinds: KindInfo[];
  /** The options of the first question, in order. */
  ways: { id: Way; name: string; description: string }[];
  services: Service[];
  /** The ways to sign in with a ChatGPT plan, in order. */
  sign_in_methods: SignInMethod[];
  /** The ways to sign in with a GitHub Copilot plan, in order. */
  copilot_sign_in_methods: SignInMethod<CopilotClient>[];
}

/** How a ChatGPT session is signed in: as the Codex CLI, or as an agent of the account. */
export type SignInMethodId = 'codex' | 'agent';

/** Who signs in to GitHub for a Copilot plan: Kelpy's GitHub app, or VS Code's Copilot. */
export type CopilotClient = 'kelpy' | 'vs-code';

export interface SignInMethod<Id = SignInMethodId> {
  id: Id;
  name: string;
  pros: string;
  cons: string;
  /** When to choose it. */
  recommended: string;
}

export interface ProviderUpdate extends ProviderConfig {
  /** Omitted keeps the key entered earlier; an empty string forgets it. */
  api_key?: string;
}

/** The service of a setup under way, whose models to list. */
export interface ModelQuery {
  kind: ProviderKind;
  service: string;
  base_url?: string;
  /** The key being entered; without it, the key in use for this endpoint or the environment's. */
  api_key?: string;
}

/** The models a setup offers: the recommended ones first, then those the service lists. */
export interface ModelList {
  models: { id: string; recommended: boolean }[];
  /** Why the service's own list is missing. */
  error: string | null;
}

export interface ChatGptAccount {
  sub: string;
  email: string | null;
}

export interface ChatGptStatus {
  /** The account signed in for this session of Kelpy. */
  signed_in: ChatGptAccount | null;
  /** How the session was signed in. */
  method: SignInMethodId | null;
  /** The session stays signed in on this computer across restarts, until a sign-out. */
  kept: boolean;
  /** The email of the account Kelpy is registered for as an agent. */
  registered: string | null;
}

/** An event of a sign-in with a code: the code to approve first, then the outcome. */
export type CodeEvent =
  | { type: 'code'; verification_url: string; user_code: string; expires_in: number; qr: string }
  | { type: 'signed_in'; account: ChatGptAccount }
  | { type: 'failed'; code: string; error: string };

export interface ChatGptModel {
  slug: string;
  display_name: string;
}

export interface CopilotStatus {
  /** The GitHub login signed in for this session of Kelpy. */
  signed_in: string | null;
  /** `github.com`, or the GitHub Enterprise tenant such as `acme.ghe.com`. */
  domain: string | null;
  client: CopilotClient | null;
  /** The session stays signed in on this computer across restarts, until a sign-out. */
  kept: boolean;
}

/** A Copilot model's price, in credits per million tokens. */
export interface CopilotPrices {
  input: number;
  output: number;
  cache_read: number | null;
}

export interface CopilotModel {
  id: string;
  name: string;
  vendor: string | null;
  /** None when the plan's list does not say; all zero for an included model. */
  prices: CopilotPrices | null;
  /** On a plan billed in premium requests, how many each request uses: 0 for an included model, 1, 10. */
  multiplier?: number | null;
  window: number | null;
  max_output: number | null;
  vision: boolean;
  tools: boolean;
}

export interface CopilotPlan {
  plan: string | null;
  api: string;
  /** This month's allowance for the models that cost, when GitHub tells it. */
  allowance: {
    unit: 'credits' | 'requests';
    entitlement: number;
    used: number;
    unlimited: boolean;
    overage: boolean;
  } | null;
  /** When the allowance starts again, such as `2027-01-01`. */
  resets: string | null;
}

/** An event of a Copilot sign-in: the code to approve first, then the outcome. */
export type CopilotCodeEvent =
  | { type: 'code'; verification_url: string; user_code: string; expires_in: number; qr: string }
  | { type: 'signed_in'; login: string }
  | { type: 'failed'; code: string; error: string };

/** What OpenAI brings back to the redirect page. */
export interface ChatGptCallback {
  code: string | null;
  state: string | null;
  client_id: string | null;
  error: string | null;
}

export interface LocalModel {
  name: string;
  /** Bytes on disk. */
  size: number;
  /** Runs on ollama.com, not on Ollama's computer: prompts leave the network. */
  cloud: boolean;
}

export interface Suggestion {
  name: string;
  /** Bytes to download. */
  size: number;
  /** Bytes of RAM the computer should have. */
  memory: number;
  description: string;
}

export interface Download {
  base_url: string;
  model: string;
  status: string;
  completed: number;
  total: number;
  done: boolean;
  error: string | null;
}

export interface OllamaStatus {
  base_url: string;
  running: boolean;
  error: string | null;
  /** Whether the `ollama` program is installed on the computer running Kelpy. */
  installed: boolean;
  models: LocalModel[];
  /** RAM of the computer running Kelpy, in bytes, if known. */
  memory: number | null;
  suggestions: Suggestion[];
  downloads: Download[];
}

/** A message sent while an answer was being written: it waits for the answer's next step. */
export interface QueuedMessage {
  id: number;
  /** Its text as it will be stored, with a line for each image. */
  content: string;
}

/**
 * What the stream of an answer carries, and of the answers going on after it for the messages sent meanwhile: each
 * ends with `done`, then the next starts with those messages, as `user`. A message sent while an answer is written
 * gets `queued` alone.
 */
export type ChatEvent =
  | { type: 'queued'; message: QueuedMessage }
  | { type: 'user'; message: Message }
  | { type: 'started'; message: Message }
  | { type: 'delta'; text: string }
  /** An action of the answer, new or changed. */
  | { type: 'action'; action: Action }
  | { type: 'done'; message: Message; error: string | null; summarised_through: number | null };

/** A change in Kelpy, made by this page, another one or another interface. */
export type RuntimeEvent =
  | { type: 'session_created'; session: Session }
  /** Its title, its explanations, or the time of its last message. */
  | { type: 'session_changed'; session: Session }
  | { type: 'session_deleted'; id: number }
  | AnswerEvent
  /** The messages waiting for the answer of a conversation: those waiting now, and those back to the administrator. */
  | { type: 'queue_changed'; session_id: number; queued: QueuedMessage[]; returned: QueuedMessage[] }
  /** An operation the administrator asked for started or ended. */
  | { type: 'action_changed'; session_id: number; action: Action }
  /** The conversations with an action waiting for approval, now. */
  | { type: 'approvals_waiting'; sessions: number[] }
  /** Changes made outside Kelpy were found or settled: read them again. */
  | { type: 'differences_changed' }
  /** The secrets or the vault changed: read them again. */
  | { type: 'secrets_changed' }
  /** The files uploaded changed: read them again. */
  | { type: 'files_changed' }
  /** A remote connection asks to be allowed, was decided, or ended: read them again. */
  | { type: 'connections_changed' }
  /** Minion mode was turned on or off, or closed by itself. */
  | { type: 'minion_changed' }
  /** The provider, or what it needs to answer, changed: read it again. */
  | { type: 'provider_changed' }
  /** The administrator's likely next message, written after the answer `after`. */
  | { type: 'suggestion'; session_id: number; after: number; text: string }
  /** Suggesting the next message was turned on or off. */
  | { type: 'suggestions_changed'; enabled: boolean }
  /** Restarting as administrator became possible, started, or failed: read it again. */
  | { type: 'elevation_changed' }
  /** Some events were missed: read again everything shown. */
  | { type: 'resync' }
  /** Kelpy is stopping: the last event. */
  | { type: 'stopping' };

/** An answer started, after the user's message, or ended; the text in between comes from following the answer. */
export type AnswerEvent =
  | { type: 'answer_started'; session_id: number; user: Message; answer: Message }
  | {
      type: 'answer_ended';
      session_id: number;
      message: Message;
      error: string | null;
      summarised_through: number | null;
    };

/** The runtime did not answer: Kelpy stopped, or the connection to it dropped. */
export class Unreachable extends Error {
  constructor() {
    super('Kelpy cannot be reached');
  }
}

/** The request needs a session: sign in with the access code first. */
export class Unauthorized extends Error {
  constructor() {
    super('not signed in');
  }
}

/** An error reported by the runtime, with a stable `code` such as `not_configured` or `missing_key`. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

export type SignInResult =
  | { ok: true }
  | { ok: false; reason: 'wrong-code' }
  | { ok: false; reason: 'too-many-attempts'; retryAfter: number }
  | { ok: false; reason: 'error'; message: string };

async function request(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  headers.set('Accept', 'application/json');
  if (init.body !== undefined && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
  const session = loadSession();
  if (session !== null) {
    // The session goes only to the Kelpy that issued it (see `identify`).
    const identity = await identify(session);
    if (identity === 'ended') {
      forgetSession(session);
      throw new Unauthorized();
    }
    if (identity !== 'kelpy') {
      connection.reachable = false;
      throw new Unreachable();
    }
    headers.set('Authorization', `Bearer ${session.session}`);
  }
  let response: Response;
  try {
    response = await fetch(path, { ...init, headers });
  } catch (reason: unknown) {
    if (init.signal?.aborted) {
      throw reason;
    }
    distrust();
    connection.reachable = false;
    throw new Unreachable();
  }
  connection.reachable = true;
  if (response.status === 401) {
    forgetSession(session);
    throw new Unauthorized();
  }
  if (!response.ok) {
    const body = (await response.json().catch(() => ({}))) as {
      code?: string;
      error?: string;
    };
    throw new ApiError(response.status, body.code ?? 'error', body.error ?? `request failed (${response.status})`);
  }
  return response;
}

async function json<T>(path: string, init?: RequestInit): Promise<T> {
  return (await (await request(path, init)).json()) as T;
}

export const fetchStatus = (signal?: AbortSignal) => json<RuntimeStatus>('/api/status', { signal });

/** How Kelpy restarts with administrator rights: the system's prompt on this computer, `sudo` in Kelpy's terminal,
 * or by hand. */
export type ElevationHow = 'prompt' | 'terminal' | 'command';

/** Whether Kelpy has administrator rights, how it can restart with them, and where a restart asked for is. */
export type ElevationView = {
  elevated: boolean;
  how: ElevationHow | null;
} & (
  | { step: 'idle' }
  /** The system's prompt is open, or `sudo` asks for the password. */
  | { step: 'prompt' }
  /** Handing over to the new Kelpy: this page reloads once it answers. */
  | { step: 'restarting' }
  | { step: 'failed'; reason: string }
);

export const fetchElevation = () => json<ElevationView>('/api/elevation');

/** Asks Kelpy to restart as administrator, through the system's prompt. */
export const askElevation = async () => {
  await request('/api/elevation', { method: 'POST' });
};

/** Cancels the restart while the system's prompt is open. */
export const cancelElevation = async () => {
  await request('/api/elevation', { method: 'DELETE' });
};

/** Which memory of the server Kelpy uses: its own, or shared with the other administrators of the computer. */
export type MemoryUse = 'private' | 'shared';

export interface MemoryView {
  /** The memory used now. */
  use: MemoryUse;
  /** The memory chosen, as recorded: the shared one, when Kelpy could not open it, differs from the one used. */
  chosen: MemoryUse;
  /** Where the shared memory is. */
  shared: string | null;
  /** Why the memory used is not the one asked for: the rights the shared one needs, or a choice not recorded. */
  problem: string | null;
}

export const fetchMemory = () => json<MemoryView>('/api/memory');

/**
 * Asks Kelpy to restart with the memory `use`, as administrator for the shared one when it is not. Kelpy using it
 * already only records it as the one chosen, if it was not: then the memory as it is now comes back. `restarts` says
 * whether Kelpy restarts.
 */
export const chooseMemory = async (use: MemoryUse): Promise<{ restarts: boolean; memory: MemoryView | null }> => {
  const response = await request('/api/memory', { method: 'POST', body: JSON.stringify({ use }) });
  return {
    restarts: response.status === 202,
    memory: response.status === 200 ? ((await response.json()) as MemoryView) : null,
  };
};

export const fetchProvider = () => json<ProviderInfo>('/api/provider');

/** Whether the next message is suggested after each answer, for every conversation. */
export const fetchSuggestions = () => json<{ enabled: boolean }>('/api/suggestions');

export const saveSuggestions = (enabled: boolean) =>
  json<{ enabled: boolean }>('/api/suggestions', { method: 'PUT', body: JSON.stringify({ enabled }) });

export const saveProvider = (update: ProviderUpdate) =>
  json<ProviderInfo>('/api/provider', {
    method: 'PUT',
    body: JSON.stringify(update),
  });

/** A POST, because the query may carry the key being entered. */
export const fetchModels = (query: ModelQuery) =>
  json<ModelList>('/api/provider/models', {
    method: 'POST',
    body: JSON.stringify(query),
  });

export const fetchChatGpt = () => json<ChatGptStatus>('/api/chatgpt');

/** Starts a sign-in with ChatGPT; returns OpenAI's page to open. With `keep`, it stays across restarts. */
export const startChatGptSignIn = (keep: boolean) =>
  json<{ url: string }>('/api/chatgpt/sign-in', {
    method: 'POST',
    body: JSON.stringify({ keep }),
  });

/**
 * Signs in as the Codex CLI, calling `onEvent` with the code to approve, then with the outcome. Resolves when the
 * sign-in ends; aborting `signal` abandons it. With `keep`, the sign-in stays across restarts.
 */
export async function signInWithCode(
  onEvent: (event: CodeEvent) => void,
  keep: boolean,
  signal?: AbortSignal,
): Promise<void> {
  const response = await request('/api/chatgpt/code', {
    method: 'POST',
    body: JSON.stringify({ keep }),
    headers: { Accept: 'text/event-stream' },
    signal,
  });
  await readEvents(response, onEvent);
}

/** The agent registration as the text of a file for another Kelpy. */
export const fetchAgentFile = () => json<{ text: string }>('/api/chatgpt/agent');

/** Uses another Kelpy's agent registration file; returns the email of its account. */
export const useAgentFile = (text: string) =>
  json<{ registered: string | null }>('/api/chatgpt/agent', {
    method: 'PUT',
    body: JSON.stringify({ text }),
  });

/** Forgets the agent registration: the next sign-in as an agent registers again, with any account. */
export const forgetRegistration = () => json<ChatGptStatus>('/api/chatgpt/agent', { method: 'DELETE' });

export const finishChatGptSignIn = (callback: ChatGptCallback) =>
  json<ChatGptAccount>('/api/chatgpt/callback', {
    method: 'POST',
    body: JSON.stringify(callback),
  });

export const fetchChatGptModels = () => json<ChatGptModel[]>('/api/chatgpt/models');

/**
 * Ends the ChatGPT session. `revoked`: OpenAI confirmed the revocation; `forgotten`: the session kept on this computer,
 * if any, was deleted.
 */
export const signOutOfChatGpt = () =>
  json<{ revoked: boolean; forgotten: boolean }>('/api/chatgpt/sign-out', {
    method: 'POST',
    body: '{}',
  });

export const fetchCopilot = () => json<CopilotStatus>('/api/copilot');

/**
 * Signs in to GitHub for a Copilot plan, calling `onEvent` with the code to approve, then with the outcome. Resolves
 * when the sign-in ends; aborting `signal` abandons it. `domain` is `github.com` or a GitHub Enterprise tenant; with
 * `keep`, the sign-in stays across restarts.
 */
export async function signInToCopilot(
  onEvent: (event: CopilotCodeEvent) => void,
  sign_in: { client: CopilotClient; domain: string; keep: boolean },
  signal?: AbortSignal,
): Promise<void> {
  const response = await request('/api/copilot/code', {
    method: 'POST',
    body: JSON.stringify(sign_in),
    headers: { Accept: 'text/event-stream' },
    signal,
  });
  await readEvents(response, onEvent);
}

export const fetchCopilotPlan = () => json<CopilotPlan>('/api/copilot/plan');

export const fetchCopilotModels = () => json<CopilotModel[]>('/api/copilot/models');

/** Ends the Copilot session. `forgotten`: the session kept on this computer, if any, was deleted. */
export const signOutOfCopilot = () =>
  json<{ forgotten: boolean }>('/api/copilot/sign-out', {
    method: 'POST',
    body: '{}',
  });

/** The page OpenAI sends the browser back to, with a fixed path. */
const CHATGPT_RETURN = '/auth/callback';
const CHATGPT_RETURN_KEY = 'kelpy.chatgpt-callback';

/**
 * Runs first on every page load. On OpenAI's return page, keeps the parameters for this tab and moves on to the
 * Web UI's own address, leaving no code in the address bar or the history. Returns whether the page is moving on.
 */
export function keepChatGptReturn(): boolean {
  if (window.location.pathname !== CHATGPT_RETURN) {
    return false;
  }
  const params = new URLSearchParams(window.location.search);
  const callback: ChatGptCallback = {
    code: params.get('code'),
    state: params.get('state'),
    client_id: params.get('client_id'),
    error: params.get('error'),
  };
  sessionStorage.setItem(CHATGPT_RETURN_KEY, JSON.stringify(callback));
  window.location.replace('/');
  return true;
}

/** The parameters kept by `keepChatGptReturn`, once. */
export function takeChatGptReturn(): ChatGptCallback | null {
  const kept = sessionStorage.getItem(CHATGPT_RETURN_KEY);
  sessionStorage.removeItem(CHATGPT_RETURN_KEY);
  return kept === null ? null : (JSON.parse(kept) as ChatGptCallback);
}

export const fetchOllama = (baseUrl: string) =>
  json<OllamaStatus>(`/api/ollama?${new URLSearchParams(baseUrl ? { base_url: baseUrl } : {})}`);

/**
 * Downloads a model into Ollama, or follows its download, calling `onProgress` as it goes. Resolves when the download
 * ends. Aborting `signal` only stops following: the download goes on.
 */
/** How Ollama would be installed on this computer, to approve. */
export interface OllamaInstaller {
  command: string;
  notes: string[];
}

/** An installation's progress: the installer's output so far. */
export interface OllamaInstallation {
  command: string;
  output: string;
  done: boolean;
  error: string | null;
}

export const fetchOllamaInstaller = () =>
  json<OllamaInstaller>('/api/ollama/install', { method: 'POST', body: JSON.stringify({ preview: true }) });

/** Installs Ollama, or follows the installation under way, until it ends. */
export async function installOllama(
  onProgress: (installation: OllamaInstallation) => void,
  signal?: AbortSignal,
): Promise<void> {
  const response = await request('/api/ollama/install', {
    method: 'POST',
    body: '{}',
    headers: { Accept: 'text/event-stream' },
    signal,
  });
  await readEvents(response, onProgress);
}

export async function downloadModel(
  baseUrl: string,
  model: string,
  onProgress: (download: Download) => void,
  signal?: AbortSignal,
): Promise<void> {
  const response = await request('/api/ollama/download', {
    method: 'POST',
    body: JSON.stringify({ base_url: baseUrl, model }),
    headers: { Accept: 'text/event-stream' },
    signal,
  });
  await readEvents(response, onProgress);
}

export const fetchSessions = () => json<Session[]>('/api/sessions');

export const createSession = (modes: Modes) =>
  json<Session>('/api/sessions', { method: 'POST', body: JSON.stringify(modes) });

export const renameSession = (id: number, title: string) =>
  json<Session>(`/api/sessions/${id}`, {
    method: 'PATCH',
    body: JSON.stringify({ title }),
  });

/** Changes some of a conversation's modes. */
export const setModes = (id: number, modes: Partial<Modes>) =>
  json<Session>(`/api/sessions/${id}`, {
    method: 'PATCH',
    body: JSON.stringify(modes),
  });

/**
 * Approves or denies an action waiting for a decision. Approving can switch the conversation to an Approval mode in
 * which the action would not have asked, or, with `always`, approve the action's kind of risk for every later
 * command of the conversation.
 */
export async function decideAction(
  sessionId: number,
  actionId: number,
  decision: 'approve' | 'deny',
  switchTo?: Approval,
  always = false,
): Promise<void> {
  await request(`/api/sessions/${sessionId}/actions/${actionId}`, {
    method: 'POST',
    body: JSON.stringify({ decision, switch_to: switchTo, always }),
  });
}

/** Revokes "Always approve" for a kind of risk in a conversation: its commands ask again. */
export const revokeAlways = (id: number, risk: string) =>
  json<Session>(`/api/sessions/${id}`, {
    method: 'PATCH',
    body: JSON.stringify({ revoke_always: risk }),
  });

/** Stops an action running. The answer goes on, and the model is told that the administrator stopped it. */
export async function stopAction(sessionId: number, actionId: number): Promise<void> {
  await request(`/api/sessions/${sessionId}/actions/${actionId}/stop`, { method: 'POST' });
}

/** Puts a file back from the backup of a change: without `fingerprint`, only shows what would change. */
export const restoreAction = (sessionId: number, actionId: number, fingerprint: string | null) =>
  json<Operated>(`/api/sessions/${sessionId}/actions/${actionId}/restore`, {
    method: 'POST',
    body: operation(fingerprint),
  });

export const fetchDifferences = () => json<Difference[]>('/api/differences');

/** Checks the server now for changes made outside Kelpy. */
export const checkDifferences = () => json<Difference[]>('/api/differences/check', { method: 'POST' });

/** Keeps what was found: it is expected from now on. */
export async function acceptDifference(id: number): Promise<void> {
  await request(`/api/differences/${id}/accept`, { method: 'POST' });
}

/** Puts Kelpy's version of a file back, as an operation in the conversation: without `fingerprint`, only shows it. */
export const putBack = (sessionId: number, id: number, fingerprint: string | null) =>
  json<Operated>(`/api/sessions/${sessionId}/differences/${id}/put-back`, {
    method: 'POST',
    body: operation(fingerprint),
  });

/** The handover report of a conversation, in Markdown. */
export async function fetchReport(id: number): Promise<string> {
  return (await request(`/api/sessions/${id}/report`)).text();
}

/** The operations of a conversation that succeeded, as JSON text. */
export async function fetchExport(id: number): Promise<string> {
  return JSON.stringify(await json<unknown>(`/api/sessions/${id}/export`), null, 2);
}

export async function deleteSession(id: number): Promise<void> {
  await request(`/api/sessions/${id}`, { method: 'DELETE' });
}

export const fetchConversation = (id: number) => json<Conversation>(`/api/sessions/${id}/messages`);

/** Takes back a message waiting for the answer: it is not sent, and comes back through `queue_changed`. */
export async function unqueueMessage(id: number, queued: number): Promise<void> {
  await request(`/api/sessions/${id}/queue/${queued}`, { method: 'DELETE' });
}

export async function cancelAnswer(id: number): Promise<void> {
  await request(`/api/sessions/${id}/cancel`, { method: 'POST' }).catch((reason: unknown) => {
    // Already finished: nothing to stop.
    if (!(reason instanceof ApiError && reason.status === 404)) {
      throw reason;
    }
  });
}

/** Kelpy sends a keep-alive every 15 seconds: a longer silence is a dropped connection, and its stream ends. */
export const SILENCE = 45_000;

/**
 * Sends a message, with the uploaded `images` by name, and calls `onEvent` for each event of the answer, as it is
 * written. While an answer is being written, the message waits for it instead: `queued` alone. Resolves when the
 * stream ends, also when it drops in silence. Aborting `signal` only stops listening: the answer goes on and is saved
 * on the server.
 */
export async function sendMessage(
  id: number,
  content: string,
  images: string[],
  onEvent: (event: ChatEvent) => void,
  signal?: AbortSignal,
): Promise<void> {
  const response = await request(`/api/sessions/${id}/messages`, {
    method: 'POST',
    body: JSON.stringify({ content, images }),
    headers: { Accept: 'text/event-stream' },
    signal,
  });
  await readEvents(response, onEvent, SILENCE);
}

/**
 * Follows the answer being written in a conversation, from where it is: first `started` with the text so far, then
 * the rest, and the answers going on after it. Resolves when the last one ends, or the stream drops in silence; fails
 * with `not_running` when there is none.
 */
export async function followAnswer(
  id: number,
  onEvent: (event: ChatEvent) => void,
  signal?: AbortSignal,
): Promise<void> {
  // The answer may take as long as `SILENCE` to begin too: a connection that died without closing never would. Only
  // its beginning: the signal of a request ends its stream too, which then has its own bound on silence.
  const begun = new AbortController();
  const late = setTimeout(() => begun.abort(), SILENCE);
  let response: Response;
  try {
    response = await request(`/api/sessions/${id}/answer`, {
      headers: { Accept: 'text/event-stream' },
      signal: signal ? AbortSignal.any([signal, begun.signal]) : begun.signal,
    });
  } catch (reason: unknown) {
    if (begun.signal.aborted && !signal?.aborted) {
      checkConnection();
      throw new Unreachable();
    }
    throw reason;
  } finally {
    clearTimeout(late);
  }
  await readEvents(response, onEvent, SILENCE);
}

/**
 * Opens the stream of Kelpy's events. Resolves once Kelpy has subscribed this page: nothing that happens from then
 * on is missed. Aborting `signal` closes the stream.
 */
export const openEvents = (signal: AbortSignal) =>
  request('/api/events', { headers: { Accept: 'text/event-stream' }, signal });

/**
 * Reads a Server-Sent Events stream of JSON events until it ends. With `silence`, a stream quiet for longer, in
 * milliseconds, is taken as dropped and ends. A stream that fails fails with `Unreachable`; whether Kelpy can be
 * reached is checked at once, as a stream can drop alone.
 */
export async function readEvents<T>(response: Response, onEvent: (event: T) => void, silence?: number): Promise<void> {
  if (!response.body) {
    return;
  }
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let quiet: ReturnType<typeof setTimeout> | undefined;
  let buffer = '';
  for (;;) {
    if (silence !== undefined) {
      // Cancelling makes the pending read return as at the stream's end.
      quiet = setTimeout(() => void reader.cancel(), silence);
    }
    let read: ReadableStreamReadResult<string>;
    try {
      read = await reader.read();
    } catch (reason: unknown) {
      if (reason instanceof DOMException && reason.name === 'AbortError') {
        throw reason;
      }
      checkConnection();
      throw new Unreachable();
    } finally {
      clearTimeout(quiet);
    }
    const { value, done } = read;
    if (done) {
      return;
    }
    buffer += value.replace(/\r\n/g, '\n');
    let end: number;
    while ((end = buffer.indexOf('\n\n')) >= 0) {
      const block = buffer.slice(0, end);
      buffer = buffer.slice(end + 2);
      const data = block
        .split('\n')
        .filter((line) => line.startsWith('data:'))
        .map((line) => line.slice(5).trimStart())
        .join('\n');
      if (data) {
        onEvent(JSON.parse(data) as T);
      }
    }
  }
}

/** Exchanges the access code for a session, which every request sends from then on. */
export async function signIn(code: string): Promise<SignInResult> {
  const response = await fetch('/api/session', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ code }),
  });
  if (response.ok) {
    saveSession((await response.json()) as StoredSession);
    return { ok: true };
  }
  if (response.status === 401) {
    return { ok: false, reason: 'wrong-code' };
  }
  if (response.status === 429) {
    const retryAfter = Number(response.headers.get('Retry-After')) || 10;
    return { ok: false, reason: 'too-many-attempts', retryAfter };
  }
  return {
    ok: false,
    reason: 'error',
    message: `sign-in failed (${response.status})`,
  };
}

/** Asks Kelpy to stop: the runtime finishes what it can within its grace period, then exits. */
export async function stopKelpy(): Promise<void> {
  await request('/api/shutdown', { method: 'POST' });
}

/** Ends the session. This browser forgets it even when Kelpy cannot be reached. */
export async function signOut(): Promise<void> {
  const session = loadSession();
  try {
    await request('/api/session', { method: 'DELETE' });
  } catch (reason: unknown) {
    // Already ended, or Kelpy is not there to forget it: either way, nobody can use it once this browser forgets it.
    if (!(reason instanceof Unauthorized || reason instanceof Unreachable)) {
      throw reason;
    }
  } finally {
    forgetSession(session);
  }
}

/**
 * Takes the access code from a one-click link (`/#code=…`) and removes it from the address bar and the history
 * entry, so it is not left on screen or in the browser history.
 */
export function takeCodeFromLink(): string | null {
  const match = /^#code=([^&]*)/.exec(window.location.hash);
  if (!match) {
    return null;
  }
  history.replaceState(history.state, '', window.location.pathname + window.location.search);
  return decodeURIComponent(match[1]);
}

/** A size in bytes, in gigabytes with one decimal: `6.6 GB`. */
export function gigabytes(bytes: number): string {
  return `${(bytes / 1e9).toFixed(1)} GB`;
}

export function describe(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason);
}

export type VaultState = 'none' | 'locked' | 'unlocked';

/** A way to unlock the vault. */
export type UnlockView = { kind: 'passphrase' } | { kind: 'ssh_key'; label: string; fingerprint: string };

/** Every secret by name, never a value, with the vault and the SSH agent's keys. */
export interface SecretsView {
  vault: { state: VaultState; problem: string | null; unlocks: UnlockView[] };
  /** The administrator's secrets, which every conversation can use. */
  shared: { name: string; kept: boolean }[];
  /** The secrets the conversations generated, which last until Kelpy stops. */
  generated: { session_id: number; name: string }[];
  agent_keys: AgentKey[];
  /** Why the SSH agent's keys could not be listed. */
  agent_problem: string | null;
}

export interface AgentKey {
  label: string;
  fingerprint: string;
  /** Whether it can unlock a vault: Ed25519 and RSA keys can. */
  usable: boolean;
}

/** How to open the vault; `fingerprint: null` tries every key of the agent. */
export type UnlockRequest = { method: 'passphrase'; passphrase: string } | { method: 'ssh_key'; fingerprint: string | null };

export const fetchSecrets = () => json<SecretsView>('/api/secrets');

const post = (path: string, body: unknown = {}) =>
  request(path, { method: 'POST', body: JSON.stringify(body) }).then(() => undefined);

export const addSecret = (name: string, value: string, keep: boolean) => post('/api/secrets', { name, value, keep });

export const removeSecret = (name: string) =>
  request(`/api/secrets/${encodeURIComponent(name)}`, { method: 'DELETE' }).then(() => undefined);

/** The value of one of the administrator's secrets, or of one a conversation generated. */
export const secretValue = async (name: string, sessionId: number | null) =>
  (
    await json<{ value: string }>(`/api/secrets/${encodeURIComponent(name)}/value`, {
      method: 'POST',
      body: JSON.stringify({ session_id: sessionId }),
    })
  ).value;

export const keepSecret = (name: string, sessionId: number | null) =>
  post(`/api/secrets/${encodeURIComponent(name)}/keep`, { session_id: sessionId });

export const createVault = (unlock: UnlockRequest) => post('/api/vault', unlock);
export const unlockVault = (unlock: UnlockRequest) => post('/api/vault/unlock', unlock);
export const lockVault = () => post('/api/vault/lock');
export const deleteVault = () => request('/api/vault', { method: 'DELETE' }).then(() => undefined);
export const addUnlock = (unlock: UnlockRequest) => post('/api/vault/unlocks', unlock);
export const removeUnlock = (index: number) =>
  request(`/api/vault/unlocks/${index}`, { method: 'DELETE' }).then(() => undefined);

/** A file uploaded to Kelpy. */
export interface UploadedFile {
  name: string;
  /** Where it is on the server, as the model reads it. */
  path: string;
  size: number;
  /** Unix time, in seconds. */
  modified: number;
  /** Whether it reads as text, so that the model can read it. */
  text: boolean;
}

export const fetchFiles = () => json<UploadedFile[]>('/api/files');

/** Uploads `file`; a name already taken gets a number. */
export const uploadFile = (file: File) =>
  json<UploadedFile>(`/api/files/${encodeURIComponent(file.name)}`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/octet-stream' },
    body: file,
  });

export const deleteFile = (name: string) =>
  request(`/api/files/${encodeURIComponent(name)}`, { method: 'DELETE' }).then(() => undefined);

/** The content of the uploaded file `name`. */
export const fetchFile = async (name: string) => (await request(`/api/files/${encodeURIComponent(name)}`)).blob();

/** A remote connection: an SSH session to Kelpy's own server, or a client of Minion mode. */
export interface RemoteConnection {
  id: number;
  kind: 'ssh' | 'minion';
  /** Where it comes from, such as `203.0.113.5:51234`. */
  address: string;
  user: string;
  /** Its key, as `ssh-ed25519 SHA256:… (comment)`. */
  key: string;
  fingerprint: string;
  /** Unix time, in seconds. */
  since: number;
  allowed_by: string | null;
  /** A minion's client: its conversation, once made at its first call. */
  session_id?: number;
  /** A minion's client with Full trust: its calls run without asking. */
  trusted?: boolean;
  /**
   * A minion's client: the programs it said it is, by name, in the order seen. A client is its address and its
   * access: more than one program means several share the access.
   */
  programs?: string[];
  /** A minion's client that called by hand at least once, with curl or a script rather than its MCP client. */
  by_hand?: boolean;
}

export const fetchConnections = () =>
  json<{ waiting: RemoteConnection[]; open: RemoteConnection[] }>('/api/connections');

/** Allows or refuses a connection waiting for a decision. */
export const decideConnection = (id: number, allow: boolean) =>
  post(`/api/connections/${id}/${allow ? 'allow' : 'deny'}`, { interface: 'web' });

/** An access to Minion mode: a name and its own token. A client that sends the token is let in, or asked about when
 * the access, or the minion, confirms each new client. */
export interface MinionAccess {
  id: string;
  name: string;
  token: string;
  /** Unix time, in seconds. */
  created_at: number;
  /** Each new client that comes with its token is asked about. */
  confirm: boolean;
  /** Given for a pairing code: gone when Minion mode stops. */
  temporary?: boolean;
}

/** A pairing code waiting to be exchanged once, by a client, for a temporary access. */
export interface MinionPairing {
  /** As typed, such as `ABCD-EFGH`. */
  code: string;
  /** Unix time, in seconds, after which it is no longer exchanged. */
  expires_at: number;
}

/** Minion mode, when on: this Kelpy's tools served over MCP to another Kelpy or an MCP client. */
export interface MinionView {
  port: number;
  /** The accesses, each with the token its clients send as `Authorization: Bearer <token>`. */
  accesses: MinionAccess[];
  /** Each new client is asked about, whatever its access. */
  confirm: boolean;
  /** Each new client gets Full trust as it comes in. */
  trust_new?: boolean;
  /** The pairing code waiting, if any. */
  pairing?: MinionPairing | null;
  /** The SHA-256 fingerprint of the minion's CA, or of the owner's certificate. */
  fingerprint: string;
  /** The minion's CA, as PEM, for clients to trust; none with the owner's certificate. */
  ca_pem: string | null;
  /** On this computer only, over plain HTTP, for clients through an SSH tunnel: no certificate. */
  local?: boolean;
  /** The addresses to connect to, one for each name or address known. */
  urls: string[];
  /** The address given to clients: the one chosen when turning it on, or the first known. */
  address: string;
  /** Unix time, in seconds. */
  since: number;
  /** Closes after this many seconds without calls, if it does. */
  idle_close: number | null;
  /** Where clients are let in from without asking even when confirmed (`--minion-allow`). */
  allowed: string[];
  /** What a new client's conversation starts with (`--minion-access`, `--minion-approval`). */
  access?: Access;
  approval?: Approval;
}

/** How Minion mode starts: as last chosen, or as given on the command line. */
export interface MinionSettings {
  /** 0 lets the system choose. */
  port: number;
  /** On this computer only, over plain HTTP, for clients through an SSH tunnel. */
  local: boolean;
  /** Your certificate's file and its key's, on this computer, in place of the minion's own CA. */
  certificate: [string, string] | null;
  /** Addresses or names clients reach this computer by that it cannot see itself. */
  names: string[];
  /** Addresses or networks let in without asking even when confirmed. */
  allowed: string[];
  /** Closes after this many seconds without calls; never if null. */
  idle_close: number | null;
  /** Asks about each new client, whatever its access. */
  confirm: boolean;
  /** Gives each new client Full trust as it comes in: its calls run without asking, the floor included. */
  trust_new?: boolean;
  /** The address clients use, such as http://localhost:5539/mcp through an SSH tunnel; the first known if null. */
  address: string | null;
}

export const fetchMinion = () => json<MinionView | null>('/api/minion');

/** How Minion mode starts next. */
export const fetchMinionSettings = () => json<MinionSettings>('/api/minion/settings');

/** Turns Minion mode on, with the settings given (kept for the next start) or as last chosen, or off. */
export const setMinion = (on: boolean, settings?: MinionSettings) =>
  json<MinionView | null>('/api/minion', { method: 'POST', body: JSON.stringify({ on, settings }) });

/** A new access named `name`, with a token of its own, kept for the next starts. */
export const addMinionAccess = (name: string) =>
  json<MinionAccess>('/api/minion/accesses', { method: 'POST', body: JSON.stringify({ name }) });

/** Removes an access: its clients are dropped, and its token lets nobody in. */
export async function removeMinionAccess(id: string): Promise<void> {
  await request(`/api/minion/accesses/${encodeURIComponent(id)}`, { method: 'DELETE' });
}

/** A new token for an access: its clients are dropped, and need the new one. */
export const renewMinionAccess = (id: string) =>
  json<MinionAccess>(`/api/minion/accesses/${encodeURIComponent(id)}/token`, { method: 'POST' });

/** Asks about each new client of an access, or not. */
export async function setMinionAccessConfirm(id: string, confirm: boolean): Promise<void> {
  await request(`/api/minion/accesses/${encodeURIComponent(id)}/confirm`, {
    method: 'PUT',
    body: JSON.stringify({ confirm }),
  });
}

/** Asks about each new client whatever its access, or not, now and at the next start. */
export async function setMinionConfirm(confirm: boolean): Promise<void> {
  await request('/api/minion/confirm', { method: 'PUT', body: JSON.stringify({ confirm }) });
}

/** Gives each new client Full trust as it comes in, or not: now, and at the next start. */
export async function setMinionTrustNew(trust_new: boolean): Promise<void> {
  await request('/api/minion/trust-new', { method: 'PUT', body: JSON.stringify({ trust_new }) });
}

/** What a minion's new clients start with: System access Read-only or Full, Approval mode Ask or Auto. */
export interface MinionModes {
  access: Access;
  approval: Approval;
}

/** What new clients' conversations start with, whether Minion mode is on or off. */
export const fetchMinionModes = () => json<MinionModes>('/api/minion/modes');

/** Changes what new clients' conversations start with, now and at the next start; those made keep theirs. */
export const saveMinionModes = (modes: MinionModes) =>
  json<MinionModes>('/api/minion/modes', { method: 'PUT', body: JSON.stringify(modes) });

/** A new pairing code, in place of the one before. */
export const newMinionPairing = () => json<MinionPairing>('/api/minion/pairing', { method: 'POST' });

/** Voids the pairing code waiting. */
export async function cancelMinionPairing(): Promise<void> {
  await request('/api/minion/pairing', { method: 'DELETE' });
}

/**
 * Gives a client of Minion mode Full trust, by its connection's number, or takes it back: while on, its calls run
 * without asking, the floor included.
 */
export async function setMinionClientTrust(id: number, trusted: boolean): Promise<void> {
  await request(`/api/minion/clients/${id}/trust`, {
    method: 'PUT',
    body: JSON.stringify({ trusted, interface: 'web' }),
  });
}

/**
 * Disconnects a client of Minion mode, by its connection's number: refused from then on, until Minion mode starts
 * again or its access's token is renewed; its call under way stops.
 */
export async function disconnectMinionClient(id: number): Promise<void> {
  await request(`/api/minion/clients/${id}/disconnect`, { method: 'POST' });
}
