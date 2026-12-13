/**
 * Signed packets (`PROTOCOL.md`, "Signed packets"): what a message, an edit, a deletion, a kick and a push hint are
 * said as, so that neither the relay nor another member can say one in someone's name.
 */
import { type Keys, fromHex, idOf, toHex, utf8, verify } from './crypto.ts';
import { isObject, parse, stringify } from './json.ts';
import { isHex } from './text.ts';

/**
 * What a signed packet signs: `ghost-hangout signed v1|<chat room>|<kind>|` and `fields`, the packet's fields as a
 * compact JSON object with the signer's public key in `k` (and no `t` or `sg`).
 */
export function signedMessage(room: string, kind: string, fields: string): Uint8Array {
  return utf8(`ghost-hangout signed v1|${room}|${kind}|${fields}`);
}

/**
 * A packet of `kind` (`msg`, `edit`, `del`, `kick`) signed by `keys` for the chat room `room`: the text said in the
 * room, `{"t":"<kind>","sg":"<signature>",` and then `fields` (with `k` added) without its first brace.
 */
export function signPacket(keys: Keys, room: string, kind: string, fields: Record<string, unknown>): string {
  const { t: _t, sg: _sg, ...rest } = fields;
  const body = stringify({ ...rest, k: keys.publicHex });
  return `{"t":"${kind}","sg":"${toHex(keys.sign(signedMessage(room, kind, body)))}",${body.slice(1)}`;
}

/**
 * Reads a signed packet's text (`clear`) of `kind` said in `room`: its fields and the name of whoever signed it, or
 * null where it is not exactly what {@link signPacket} writes or its signature doesn't check out.
 */
export function openSigned(clear: string, kind: string, room: string): { fields: Record<string, unknown>; writer: string } | null {
  const head = `{"t":"${kind}","sg":"`;
  if (!clear.startsWith(head)) return null;
  const sig = clear.slice(head.length, head.length + 128);
  const after = head.length + 128;
  if (!isHex(sig, 128) || !clear.startsWith('",', after)) return null;
  const body = `{${clear.slice(after + 2)}`;
  const fields = objectOf(body);
  if (!fields || 't' in fields || 'sg' in fields || !isHex(fields.k, 66)) return null;
  const key = fromHex(fields.k);
  return verify(key, signedMessage(room, kind, body), fromHex(sig)) ? { fields, writer: idOf(key) } : null;
}

/** The JSON object `text` is; null where it is not one. */
function objectOf(text: string): Record<string, unknown> | null {
  try {
    const v = parse(text);
    return isObject(v) ? v : null;
  } catch {
    return null;
  }
}

