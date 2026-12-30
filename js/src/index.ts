/**
 * # @uplinkmessenger/uplink-sdk
 *
 * The Uplink protocol in JavaScript and TypeScript, held byte for byte to the app and to the Rust core by the same
 * test vectors: an install's keys and name, signing in to a relay's hub, rooms, a space's room, token and key made from
 * its seed, and the space's chat with its roles, all sealed end to end. The relay carries bytes it cannot read. What a
 * space's chat believes is in `PROTOCOL.md`: messages, edits and deletions are signed by their writers, rosters by the
 * space's owner or an admin, each bound to its space.
 *
 * ```ts
 * import { Keys, Space, Hub, SpaceChat } from '@uplinkmessenger/uplink-sdk';
 * const keys = Keys.generate();
 * const space = Space.create('Lobby', keys);
 * const hub = await Hub.connect('wss://satellite.im/hub', keys, 'bot');
 * const chat = await SpaceChat.open(hub, space, 'Lobby bot');
 * chat.on((e) => e.type === 'message' && console.log(e.message.name, e.message.text));
 * await chat.send('Hello from JavaScript');
 * ```
 */
export * from './crypto.ts';
export * from './space.ts';
export * from './hub.ts';
export * from './roster.ts';
export * from './chat.ts';
export * from './embed.ts';
export * from './automod.ts';
export * from './automod_signed.ts';
export * from './push.ts';
export * from './pins.ts';
export * from './moderation.ts';
export * from './groups.ts';
export { Emitter } from './emitter.ts';
export * from './text.ts';
export { parse, stringify, sortedMap } from './json.ts';
export * from './members.ts';
export * from './members_admin.ts';
export * from './usernames.ts';
