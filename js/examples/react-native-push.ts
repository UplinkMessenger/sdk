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
 * const stopKeeping = await keepPushState(chat, loadState, saveState);
 * ```
 *
 * `loadState` and `saveState` read and write {@link PushState} as JSON in the device's secure store (react-native-keychain,
 * expo-secure-store): it holds each space's push keys, which open hints, though not messages.
 *
 * On iOS a background push (`content-available`) wakes the app only now and then; for every one to be seen, register
 * with `ios: 'nse'` and open the hint in a notification service extension (in Swift, with the same steps as
 * {@link handleBackgroundPush}). On Android a data message always comes to the handler.
 */
import {
  type Hint, type KeptPushKeys, type PushKind, PushKeys, Roster, type SpaceChat, hintShows, openHint, unregisterAllPush,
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
 * What a background push needs, kept by the app where its JS can read it without the chat open (the device's secure
 * store): each space's push keys as kept ({@link PushKeys.toJSON}) and roster, by the scope a push names, with the chat
 * room they came from; and this install's id. Never the space's key: the push keys open hints and nothing else.
 */
export interface PushState {
  me: string;
  spaces: Record<string, { room: string; keys: KeptPushKeys; roster: unknown }>;
}

/**
 * Keeps what {@link handleBackgroundPush} needs for `chat`'s space: its push keys and roster, in place of what was kept
 * from the same chat before. Call it when the chat opens, and on each `roster`, `pushKeys` and `members` event
 * ({@link keepPushState} does), so the keys are the newest (in a members-only space they turn when someone is put out,
 * and the old scope is dropped) and the roster a hint is judged by is too.
 */
export function pushStateOf(chat: SpaceChat, state: PushState): PushState {
  const keys = chat.pushKeys;
  const spaces = Object.fromEntries(Object.entries(state.spaces).filter(([, s]) => s.room !== chat.room));
  spaces[keys.scope] = { room: chat.room, keys: keys.toJSON(), roster: chat.roster.toJSON() };
  return { me: chat.hub.id, spaces };
}

/**
 * Keeps `chat`'s part of the {@link PushState} now and whenever it changes: on `roster`, `pushKeys` and `members`
 * events. Put out of the space, its part is dropped. Answers the function that stops it.
 */
export async function keepPushState(
  chat: SpaceChat,
  load: () => Promise<PushState>,
  save: (s: PushState) => Promise<void>,
): Promise<() => void> {
  // One save at a time, in order, so an older state never lands after a newer one.
  let saving = Promise.resolve();
  const keep = (drop = false) => {
    saving = saving
      .then(async () => {
        const st = await load();
        const next = drop
          ? { ...st, spaces: Object.fromEntries(Object.entries(st.spaces).filter(([, s]) => s.room !== chat.room)) }
          : pushStateOf(chat, st);
        await save(next);
      })
      .catch((err) => console.warn('pushes:', (err as Error).message));
    return saving;
  };
  await keep();
  return chat.on((e) => {
    if (e.type === 'roster' || e.type === 'pushKeys' || e.type === 'members') void keep();
    else if (e.type === 'removed') void keep(true);
  });
}

/** A push that came while the app was in the background: opened and shown, or dropped. */
export async function handleBackgroundPush(m: RemoteMessage, notifee: Notifee, loadState: () => Promise<PushState>): Promise<void> {
  const state = await loadState();
  const scope = typeof m.data?.s === 'string' ? m.data.s : '';
  const space = state.spaces[scope];
  const keys = space && PushKeys.fromJson(space.keys);
  const roster = space && Roster.fromJson(space.roster);
  // Keys kept from before a members-only key turned name another scope, and open nothing said since.
  if (!keys || keys.scope !== scope || !roster) return;
  await show(m, notifee, { keys, me: state.me, roster });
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
