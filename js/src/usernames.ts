/** Premium names on the signed-in Uplink device. This client is for trusted
 * local scripts only. Do not put an app API token in a website or bundle. */
export interface UsernameRegistrationPlan {
  readonly names: readonly string[];
  readonly duplicates: number;
  /** Total mint cost in MON base units. Network gas is additional. */
  readonly totalWei: bigint;
}

export type UsernameRegistrationState = 'queued' | 'ready' | 'unavailable' | 'paused' | 'skipped' | 'pending' | 'registered';
export interface UsernameRegistrationProgress {
  readonly ticket: string;
  /** The user left review. A pending transaction may still be in flight. */
  readonly closed: boolean;
  readonly states: Readonly<Record<string, UsernameRegistrationState>>;
}

const states = new Set(['queued', 'ready', 'unavailable', 'paused', 'skipped', 'pending', 'registered']);
const ticketId = /^[0-9a-f]{48}$/;
function list(names: readonly string[]): string[] {
  if (!Array.isArray(names) || names.length < 1 || names.length > 32 ||
      Array.from(names).some(n => typeof n !== 'string' || n.length > 128 || !n.trim() || /[,;\s]/.test(n.trim()))) {
    throw new TypeError('Supply 1–32 usernames, one per entry.');
  }
  return Array.from(names);
}
function record(input: unknown): input is Record<string, unknown> {
  return input !== null && typeof input === 'object' && !Array.isArray(input);
}
function progress(result: Record<string, unknown>, expected?: string): UsernameRegistrationProgress {
  const { ticket, closed, states: values } = result;
  if (typeof ticket !== 'string' || !ticketId.test(ticket) || (expected !== undefined && ticket !== expected) ||
      typeof closed !== 'boolean' || !record(values) || Object.keys(values).length < 1 || Object.keys(values).length > 32 ||
      Object.values(values).some(value => typeof value !== 'string' || !states.has(value))) {
    throw new Error('Invalid Uplink review response.');
  }
  return { ticket, closed, states: Object.freeze(values) as Readonly<Record<string, UsernameRegistrationState>> };
}

/** Calls only the local Uplink app. A request opens the native wallet. No
 * method approves a price, reserves silently, signs or resubmits a payment. */
export class UsernameRegistrations {
  readonly #token: string;
  readonly #port: number;
  constructor(token: string, port = 8765) {
    if (typeof token !== 'string' || token.length < 32 || /\s/.test(token)) throw new TypeError('Expected the local Uplink app API token.');
    if (!Number.isInteger(port) || port < 1 || port > 65535) throw new RangeError('Invalid local port.');
    this.#token = token;
    this.#port = port;
  }

  /** Validate and deduplicate locally in the app. No lookup, hold or signature. */
  async prepare(names: readonly string[]): Promise<UsernameRegistrationPlan> {
    const input = list(names);
    const result = await this.#call('prepare', { names: input });
    const { names: canonical, duplicates, totalWei } = result;
    if (!Array.isArray(canonical) || typeof duplicates !== 'number' || !Number.isSafeInteger(duplicates) || duplicates < 0 ||
        canonical.length + duplicates !== input.length || new Set(canonical).size !== canonical.length ||
        typeof totalWei !== 'string' || !/^[1-9][0-9]{0,77}$/.test(totalWei)) throw new Error('Invalid Uplink price response.');
    return { names: Object.freeze(list(canonical)), duplicates, totalWei: BigInt(totalWei) };
  }

  /** Request one native review. A ticket is NOT a successful mint. */
  async register(names: readonly string[]): Promise<UsernameRegistrationProgress> {
    return progress(await this.#call('register', { names: list(names) }));
  }

  /** Read only this request. Stop on closed, missing or expired tickets.
   * Never infer that a timed-out transaction failed. */
  async progress(ticket: string): Promise<UsernameRegistrationProgress> {
    if (typeof ticket !== 'string' || !ticketId.test(ticket)) throw new TypeError('Invalid Uplink ticket.');
    return progress(await this.#call('progress', { ticket }), ticket);
  }

  async #call(method: 'prepare' | 'register' | 'progress', params: object): Promise<Record<string, unknown>> {
    const response = await fetch('http://127.0.0.1:' + this.#port + '/api/usernames.' + method, {
      method: 'POST',
      headers: { authorization: 'Bearer ' + this.#token, 'content-type': 'application/json' },
      body: JSON.stringify(params), redirect: 'error', credentials: 'omit', cache: 'no-store',
      signal: AbortSignal.timeout(15000),
    });
    const reply: unknown = await response.json();
    if (!response.ok || !record(reply) || reply.ok !== true || !record(reply.result)) {
      const code = record(reply) && record(reply.error) ? reply.error.code : null;
      const reason = typeof code === 'string' && ['unauthorized', 'not_found', 'bad_params', 'failed'].includes(code) ? code : 'unavailable';
      throw new Error('Uplink usernames.' + method + ' ' + reason + '. Check the app before retrying.');
    }
    return reply.result;
  }
}
