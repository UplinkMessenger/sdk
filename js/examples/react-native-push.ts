/**
 * Push notifications in a React Native app (Hermes), with `@react-native-firebase/messaging` for the token and the
 * pushes and `@notifee/react-native` to show them. Both are passed in, typed here by the little this example uses, so
 * it reads (and type-checks) without them; in the app, pass the real modules:
 *
 * ```ts
 * import messaging from '@react-native-firebase/messaging';
 * import notifee from '@notifee/react-native';
 * import { startPushes, handleBackgroundPush } from './react-native-push';
 *
 * // index.js, before AppRegistry: a data-only push wakes the app's JS in the background.
 * messaging().setBackgroundMessageHandler((m) => handleBackgroundPush(m, notifee, loadState));
 * // Once signed in and the space's chat is open:
 * const stop = await startPushes(chat, messaging(), notifee, Platform.OS === 'ios' ? 'apns' : 'fcm');
 * ```
 *
 * On iOS a background push (`content-available`) wakes the app only now and then; for every one to be seen, register
 * with `ios: 'nse'` and open the hint in a notification service extension (in Swift, with the same steps as
 * {@link handleBackgroundPush}). On Android a data message always comes to the handler.
 */
import {
  type Hint, type PushKind, PushKeys, Roster, type SpaceChat, fromHex, hintShows, openHint, unregisterAllPush,
} from '../src/index.ts';

/** The part of `@react-native-firebase/messaging` used here. */
export interface Messaging {
  requestPermission(): Promise<number>;
  getToken(): Promise<string>;
  getAPNSToken(): Promise<string | null>;
  onTokenRefresh(fn: (token: string) => void): () => void;
  onMessage(fn: (m: RemoteMessage) => void | Promise<void>): () => void;
  deleteToken(): Promise<void>;
}

/** A push as Firebase hands it on: the relay's data, `{u: "1", s: <scope>, h: <sealed hint>}`. */
export interface RemoteMessage {
  data?: Record<string, string | object>;
}

/** The part of `@notifee/react-native` used here. */
export interface Notifee {
  displayNotification(n: { id?: string; title?: string; body?: string; data?: Record<string, string> }): Promise<string>;
}

/** What wants waking, as the app's settings say. */
const WANTS: PushKind[] = ['leaderPost', 'replyToMe'];

/**
 * Registers this device for `chat`'s space, again whenever the token changes, and shows pushes that come while the app
 * is open. Answers the function that stops it (call it, then {@link signOut}, on signing out).
 */
export async function startPushes(chat: SpaceChat, messaging: Messaging, notifee: Notifee, platform: 'apns' | 'fcm'): Promise<() => void> {
  await messaging.requestPermission();
  // Through Firebase on Android; on iOS the APNs token itself, for a relay that speaks to APNs.
  const token = async () => (platform === 'apns' ? await messaging.getAPNSToken() : await messaging.getToken());
  const register = async (t: string | null) => {
    if (!t) return;
    try {
      await chat.registerPush({ platform, token: t, wants: WANTS, ...(platform === 'apns' ? { ios: 'bg' } : {}) });
    } catch (err) {
      // A relay that sends no pushes says so: the app goes on without them.
      console.warn('pushes:', (err as Error).message);
    }
  };
  await register(await token());
  const offToken = messaging.onTokenRefresh((t) => void register(platform === 'apns' ? null : t));
  const offMessage = messaging.onMessage((m) =>
    show(m, notifee, { keys: chat.pushKeys, me: chat.hub.id, roster: chat.roster }),
  );
  // Put out of the space: the chat has already unregistered; stop listening too.
  const offChat = chat.on((e) => {
    if (e.type === 'removed') stop();
  });
  const stop = () => {
    offToken();
    offMessage();
    offChat();
  };
  return stop;
}

/** On signing out: off every space's pushes at the relay, and the token given up. */
export async function signOut(chat: SpaceChat, messaging: Messaging): Promise<void> {
  try {
    await unregisterAllPush(chat.hub);
  } finally {
    await messaging.deleteToken();
  }
}

/**
 * What a background push needs, kept by the app where its JS can read it without the chat open (an encrypted store):
 * each space's push key and roster, as `{ [scope]: { key, roster } }`, and this install's id.
 */
export interface PushState {
  me: string;
  spaces: Record<string, { key: string; roster: unknown }>;
}

/**
 * Keeps what {@link handleBackgroundPush} needs for `chat`'s space. Call it when the chat opens and on each `roster`
 * event, so the roster a hint is judged by is the newest held.
 */
export function pushStateOf(chat: SpaceChat, state: PushState): PushState {
  const keys = chat.pushKeys;
  const key = Array.from(chat.space.key, (b) => b.toString(16).padStart(2, '0')).join('');
  return { me: chat.hub.id, spaces: { ...state.spaces, [keys.scope]: { key, roster: chat.roster.toJSON() } } };
}

/** A push that came while the app was in the background: opened and shown, or dropped. */
export async function handleBackgroundPush(m: RemoteMessage, notifee: Notifee, loadState: () => Promise<PushState>): Promise<void> {
  const state = await loadState();
  const scope = typeof m.data?.s === 'string' ? m.data.s : '';
  const space = state.spaces[scope];
  const roster = space && Roster.fromJson(space.roster);
  if (!space || !roster) return;
  await show(m, notifee, { keys: PushKeys.of(fromHex(space.key)), me: state.me, roster });
}

/** Opens the push's hint and shows it where it is for this device; drops it otherwise. */
async function show(m: RemoteMessage, notifee: Notifee, o: { keys: PushKeys; me: string; roster: Roster }): Promise<void> {
  const h = typeof m.data?.h === 'string' ? m.data.h : null;
  const hint: Hint | null = h ? openHint(o.keys, h) : null;
  if (!hint) return;
  const why = hintShows(hint, { me: o.me, roster: o.roster, wants: WANTS });
  if (!why) return;
  await notifee.displayNotification({
    // One notification a message, however many times it is pushed.
    id: hint.id,
    title: why === 'replyToMe' ? `${hint.name} replied to you` : `${hint.name} posted`,
    // The words aren't in the push: the app opens the chat at the message to show them.
    body: 'Tap to read',
    data: { scope: o.keys.scope, message: hint.id, ...(hint.thread ? { thread: hint.thread } : {}) },
  });
}
