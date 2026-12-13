/*
 * uplink.h — the C interface to Uplink for game engines (Unity, Unreal).
 *
 * One library (uplink.dll / libuplink.so / libuplink.dylib / libuplink.a on iOS), built from the Rust crate `ffi/` over
 * `uplink-core`. Only what the Unity package and the Unreal plugin need: a connection with keys to a hub, a space's
 * text chat (with the automod's holds), its members (mute, block, ban), and its call.
 *
 * Threads. Every function here is called from ONE thread, the game's main thread, except the four audio functions
 * marked "any thread" (uplink_call_push_microphone, uplink_call_pull_speaker, uplink_call_speaker_level and
 * uplink_last_error), which an engine's audio thread may call. The library runs its network on threads of its own and
 * never calls back into the game: whatever happens is queued, and uplink_poll hands it over, once a frame.
 *
 * Strings are UTF-8 and NUL-terminated, in and out. A string handed out (in an event, a member) belongs to the library
 * and stays good until the next call of uplink_poll or uplink_member_at on the same client, whichever comes first:
 * copy what you keep.
 *
 * Errors. Functions answer an uplink_result: UPLINK_OK, or a code below; uplink_last_error says more, for the thread
 * that made the call. What goes wrong later (a join refused, a message the automod blocks) comes as an event.
 *
 * Sound is 32-bit float PCM, mono, at whatever rate the caller names (the library resamples to and from 48 kHz).
 *
 * VOICE IS STUBBED in this version of the library: coming into a call is real (the call's room on the hub, who else is
 * in it, their names and mute flags, a moderator's mute), but no sound is sent or received yet: WebRTC and Opus are not
 * in the Rust core. The microphone is read for the talking flag and push-to-talk, and uplink_call_set_loopback plays
 * one's own microphone back as a speaker with one's own id, so an engine's playback can be tried alone. See
 * ffi/README.md.
 *
 * MIT licence.
 */
#ifndef UPLINK_H
#define UPLINK_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* A wrapper that links the library statically (iOS), or stands in for it, defines UPLINK_API itself first. */
#ifndef UPLINK_API
#  if defined(_WIN32)
#    if defined(UPLINK_BUILD)
#      define UPLINK_API __declspec(dllexport)
#    else
#      define UPLINK_API __declspec(dllimport)
#    endif
#  elif defined(__GNUC__) || defined(__clang__)
#    define UPLINK_API __attribute__((visibility("default")))
#  else
#    define UPLINK_API
#  endif
#endif

/* The version of this interface. A library answers it from uplink_abi_version; a wrapper refuses another. */
#define UPLINK_ABI_VERSION 1

/* ---------------------------------------------------------------------------------------------------------------- */
/* Handles and results                                                                                              */

/* A connection to one hub, with one key. Opaque. */
typedef struct uplink_client uplink_client;

/* A space joined on a client: a number, never 0, good until uplink_space_leave or uplink_client_free. */
typedef uint64_t uplink_space;

typedef enum uplink_result {
    UPLINK_OK = 0,
    UPLINK_ERR_ARGUMENT = 1,      /* a NULL, a string that isn't UTF-8, a key or link that isn't one */
    UPLINK_ERR_STATE = 2,         /* not connected yet, not in that space, not in its call */
    UPLINK_ERR_NOT_ALLOWED = 3,   /* the roster doesn't let this key do it */
    UPLINK_ERR_BLOCKED = 4,       /* the automod would block it: it was not sent */
    UPLINK_ERR_BUFFER = 5,        /* the buffer given is too small: the size needed is in *needed where asked */
    UPLINK_ERR_UNSUPPORTED = 6,   /* not in this build (see the stubs) */
    UPLINK_ERR_INTERNAL = 7
} uplink_result;

/* This library's UPLINK_ABI_VERSION. */
UPLINK_API uint32_t uplink_abi_version(void);

/* The last error on the calling thread, or "" where none. Good until the next call on that thread. Any thread. */
UPLINK_API const char *uplink_last_error(void);

/* ---------------------------------------------------------------------------------------------------------------- */
/* Keys                                                                                                             */

/* A new key: its secret, 64 hex digits and a NUL, into out (65 bytes at least). Keep it as the player's identity. */
UPLINK_API uplink_result uplink_keys_generate(char *out, size_t out_len);

/* The id (name on the hub, 32 hex digits) of the key whose secret is `secret_hex`, into out (33 bytes at least). */
UPLINK_API uplink_result uplink_keys_id(const char *secret_hex, char *out, size_t out_len);

/* ---------------------------------------------------------------------------------------------------------------- */
/* The client                                                                                                       */

/*
 * A client for the key `secret_hex`, signing in as the device `device` (64 characters at most: the game's name, say).
 * It doesn't connect until uplink_connect. Free it with uplink_client_free.
 */
UPLINK_API uplink_result uplink_client_new(const char *secret_hex, const char *device, uplink_client **out);

/* Leaves every space and call, closes the connection, and frees the client. NULL is let be. */
UPLINK_API void uplink_client_free(uplink_client *client);

/* This client's id (32 hex digits). Good while the client is. */
UPLINK_API const char *uplink_client_id(const uplink_client *client);

/*
 * Starts connecting to the hub at `url` (wss://satellite.im/hub, or ws://127.0.0.1:8811/hub for a relay on this
 * machine). UPLINK_EVENT_CONNECTED or UPLINK_EVENT_DISCONNECTED follows. After a disconnection, call it again: spaces
 * are left on a disconnection and have to be joined again.
 */
UPLINK_API uplink_result uplink_connect(uplink_client *client, const char *url);

/* Whether the client is signed in now. */
UPLINK_API int uplink_connected(const uplink_client *client);

/* ---------------------------------------------------------------------------------------------------------------- */
/* Events                                                                                                           */

typedef enum uplink_event_type {
    UPLINK_EVENT_NONE = 0,
    UPLINK_EVENT_CONNECTED = 1,        /* signed in */
    UPLINK_EVENT_DISCONNECTED = 2,     /* the connection failed or closed: text says why, code is the hub's close code */
    UPLINK_EVENT_SPACE_JOINED = 3,     /* space is in; link is its link (to hand to others) */
    UPLINK_EVENT_SPACE_FAILED = 4,     /* joining space failed: text says why. The handle is gone */
    UPLINK_EVENT_SPACE_LEFT = 5,       /* put out of the space (flag: banned), or the connection closed */
    UPLINK_EVENT_MESSAGE = 6,          /* a message, new or caught up on (this client's own too: flag MINE) */
    UPLINK_EVENT_EDITED = 7,           /* message `message_id` by `member_id` now says `text` */
    UPLINK_EVENT_DELETED = 8,          /* message `message_id` by `member_id` was taken away */
    UPLINK_EVENT_HELD = 9,             /* the automod held a message (automod_* say why): only moderators see it */
    UPLINK_EVENT_RELEASED = 10,        /* a held message `message_id` was let through by `member_id` */
    UPLINK_EVENT_SEND_FAILED = 11,     /* a send failed: text says why; automod_category where the automod blocked it */
    UPLINK_EVENT_MEMBER_JOINED = 12,   /* someone said who they are (or changed their name) */
    UPLINK_EVENT_MEMBER_LEFT = 13,
    UPLINK_EVENT_TYPING = 14,          /* flag TYPING on or off */
    UPLINK_EVENT_ROSTER = 15,          /* the roster changed: who may do what, who is muted for everyone or banned */
    UPLINK_EVENT_CALL_JOINED = 16,     /* this client is in space's call */
    UPLINK_EVENT_CALL_LEFT = 17,       /* this client is out of the call: text says why ("left", "banned", "closed") */
    UPLINK_EVENT_CALL_MEMBER_JOINED = 18, /* member_id came into the call: a speaker to play */
    UPLINK_EVENT_CALL_MEMBER_LEFT = 19,
    UPLINK_EVENT_CALL_MEMBER = 20,     /* member_id's name or flags (MUTED, SILENCED) changed */
    UPLINK_EVENT_TALKING = 21,         /* member_id (this client's own id too) started or stopped talking: flag TALKING */
    UPLINK_EVENT_CALL_MUTED = 22       /* this client's own microphone: flag MUTED, and SILENCED while it may not speak */
} uplink_event_type;

/* What `flags` may carry. */
#define UPLINK_FLAG_MINE      (1u << 0)  /* this client wrote it */
#define UPLINK_FLAG_SIGNED    (1u << 1)  /* its writer signed it */
#define UPLINK_FLAG_EDITED    (1u << 2)
#define UPLINK_FLAG_HELD      (1u << 3)  /* the automod holds it: the others don't see it until a moderator lets it */
#define UPLINK_FLAG_BANNED    (1u << 4)
#define UPLINK_FLAG_TYPING    (1u << 5)
#define UPLINK_FLAG_TALKING   (1u << 6)
#define UPLINK_FLAG_MUTED     (1u << 7)  /* they said they are muted (or, for CALL_MUTED, this client is) */
#define UPLINK_FLAG_SILENCED  (1u << 8)  /* muted for everyone by a moderator, or their role may not speak */
#define UPLINK_FLAG_REPLY     (1u << 9)  /* reply_to is set */

/* The automod's verdict, as uplink-core reads it (core/src/automod.rs). */
typedef enum uplink_automod_action {
    UPLINK_AUTOMOD_ALLOW = 0,
    UPLINK_AUTOMOD_HOLD = 1,
    UPLINK_AUTOMOD_BLOCK = 2
} uplink_automod_action;

/*
 * One event. Every pointer is non-NULL ("" where it doesn't apply) and good until the next uplink_poll on its client.
 * Fields that don't apply to a type are 0 or "".
 */
typedef struct uplink_event {
    uint32_t type;              /* uplink_event_type */
    uint32_t flags;             /* UPLINK_FLAG_* */
    uplink_space space;         /* 0 for the client's own events */
    const char *member_id;      /* who: a message's writer, a member, a speaker */
    const char *name;           /* their name */
    const char *message_id;
    const char *text;           /* a message's words, or what went wrong */
    const char *reply_to;       /* the message replied to */
    const char *link;           /* SPACE_JOINED: the space's link */
    uint64_t at;                /* ms since 1970: when a message was written */
    uint64_t edited_at;         /* ms since 1970, where FLAG_EDITED */
    int32_t code;               /* DISCONNECTED: the hub's close code, or 0 */
    uint32_t automod_action;    /* uplink_automod_action, for HELD, SEND_FAILED and a MESSAGE with FLAG_HELD */
    uint32_t automod_severity;  /* 0 to 4 */
    const char *automod_category; /* the worst reason's: slur, hate, threat, selfharm, harassment, sexual, profanity, spam, custom */
    const char *automod_matched;  /* the word found, its middle letters hidden */
} uplink_event;

/*
 * Hands over the next event, if any: answers 1 and fills *out, or 0 where none waits. Call it in a loop once a frame
 * on the main thread, until it answers 0. The previous event's strings are let go.
 */
UPLINK_API int uplink_poll(uplink_client *client, uplink_event *out);

/* ---------------------------------------------------------------------------------------------------------------- */
/* Spaces and text chat                                                                                             */

typedef enum uplink_space_kind {
    UPLINK_SPACE_VOICE = 0,   /* chat and a call */
    UPLINK_SPACE_TEXT = 1,    /* chat only */
    UPLINK_SPACE_OPEN = 2     /* a call you walk around in, with chat */
} uplink_space_kind;

/*
 * Makes a new space owned by this client's key and joins it as `name` (the name written under). *out is its handle at
 * once; UPLINK_EVENT_SPACE_JOINED carries its link. Needs a connection.
 */
UPLINK_API uplink_result uplink_space_create(uplink_client *client, const char *title, uint32_t kind,
                                             const char *name, uplink_space *out);

/* Joins the space whose link is `link` (as the app shares it), as `name`. SPACE_JOINED or SPACE_FAILED follows. */
UPLINK_API uplink_result uplink_space_join(uplink_client *client, const char *link, const char *name,
                                           uplink_space *out);

/* Leaves a space (and its call). The handle is gone. */
UPLINK_API uplink_result uplink_space_leave(uplink_client *client, uplink_space space);

/* The space's link into out; with out NULL or too small, UPLINK_ERR_BUFFER and the size needed (NUL counted) in *needed. */
UPLINK_API uplink_result uplink_space_link(uplink_client *client, uplink_space space, char *out, size_t out_len,
                                           size_t *needed);

/* Writes under another name from now on in this space. */
UPLINK_API uplink_result uplink_set_name(uplink_client *client, uplink_space space, const char *name);

/*
 * Sends `text` (reply_to: a message id, or NULL). The message comes back as UPLINK_EVENT_MESSAGE with FLAG_MINE (with
 * FLAG_HELD where the automod holds it), or UPLINK_EVENT_SEND_FAILED. Where the automod would block it, it isn't sent:
 * SEND_FAILED with automod_action BLOCK and its automod_category.
 */
UPLINK_API uplink_result uplink_send(uplink_client *client, uplink_space space, const char *text,
                                     const char *reply_to);

/* Edits one of this client's own messages: UPLINK_ERR_BLOCKED at once where the automod would block the new words. */
UPLINK_API uplink_result uplink_edit(uplink_client *client, uplink_space space, const char *message_id,
                                     const char *text);

/* Takes away one of this client's own messages, or (a moderator) anyone's. */
UPLINK_API uplink_result uplink_delete(uplink_client *client, uplink_space space, const char *message_id);

/* Says this client is typing (on 1) or stopped (0). */
UPLINK_API uplink_result uplink_typing(uplink_client *client, uplink_space space, int on);

/* Whether this client may review what the automod holds (the owner, and whoever may manage messages). */
UPLINK_API int uplink_may_review(uplink_client *client, uplink_space space);

/* Lets a held message through (a moderator). */
UPLINK_API uplink_result uplink_approve(uplink_client *client, uplink_space space, const char *message_id);

/* ---------------------------------------------------------------------------------------------------------------- */
/* Members                                                                                                          */

typedef struct uplink_member {
    const char *id;
    const char *name;
    const char *role;       /* the roster's role id: owner, admin, moderator, member, listener… */
    uint32_t flags;         /* SILENCED (muted for everyone), BANNED, MUTED (muted by this client), TALKING */
    int32_t in_call;        /* 1 while they are in the space's call */
    int32_t blocked;        /* 1 where this client blocked them */
} uplink_member;

/* How many members the space has now (who said they are here, and who is in its call). */
UPLINK_API size_t uplink_member_count(uplink_client *client, uplink_space space);

/* The index-th member, as of the last uplink_member_count. Its strings are good until the next uplink_member_at or poll. */
UPLINK_API uplink_result uplink_member_at(uplink_client *client, uplink_space space, size_t index, uplink_member *out);

/*
 * Blocks (on 1) or unblocks someone for this client, in every space: their messages, edits and typing aren't handed
 * over, and their sound is silent. Kept only while the client is: a game that keeps blocks sets them again after
 * uplink_client_new.
 */
UPLINK_API uplink_result uplink_block(uplink_client *client, const char *member_id, int on);

/* Mutes someone's sound for this client only, in this space's call. */
UPLINK_API uplink_result uplink_mute_member(uplink_client *client, uplink_space space, const char *member_id, int on);

/* Mutes someone in this space's call for everyone (the roster's; owner and admins, over those they outrank). */
UPLINK_API uplink_result uplink_mute_for_everyone(uplink_client *client, uplink_space space, const char *member_id,
                                                  int on);

/* Bans someone from the space (on 1) or lets them back (0). */
UPLINK_API uplink_result uplink_ban(uplink_client *client, uplink_space space, const char *member_id, int on);

/* ---------------------------------------------------------------------------------------------------------------- */
/* Voice                                                                                                            */

/* Comes into the space's call (a voice or open space). CALL_JOINED or CALL_LEFT follows. Comes in muted where muted is 1. */
UPLINK_API uplink_result uplink_call_join(uplink_client *client, uplink_space space, int muted);

UPLINK_API uplink_result uplink_call_leave(uplink_client *client, uplink_space space);

/* Mutes (1) or unmutes (0) this client's microphone, said to everyone in the call. */
UPLINK_API uplink_result uplink_call_set_muted(uplink_client *client, uplink_space space, int muted);

/*
 * Push-to-talk: with it on, the microphone is sent only while uplink_call_set_talk_key(…, 1) holds. Off by default.
 * Muted wins over both.
 */
UPLINK_API uplink_result uplink_call_set_push_to_talk(uplink_client *client, uplink_space space, int on);
UPLINK_API uplink_result uplink_call_set_talk_key(uplink_client *client, uplink_space space, int down);

/* Whether member_id (this client's own id too) is talking now. */
UPLINK_API int uplink_call_talking(uplink_client *client, uplink_space space, const char *member_id);

/*
 * Hands over the microphone's sound: `frames` mono float samples at `rate` Hz. Call it as the engine captures, from
 * any thread. Dropped while muted, while push-to-talk holds back, and out of a call.
 */
UPLINK_API uplink_result uplink_call_push_microphone(uplink_client *client, uplink_space space, const float *samples,
                                                     size_t frames, uint32_t rate);

/*
 * Fills `out` with `frames` mono float samples at `rate` Hz of member_id's sound, for the engine to place where that
 * player stands. Answers how many were real sound; the rest is filled with silence. Any thread (an engine's audio
 * thread). Silent for someone blocked, muted by this client, or silenced.
 */
UPLINK_API size_t uplink_call_pull_speaker(uplink_client *client, uplink_space space, const char *member_id,
                                           float *out, size_t frames, uint32_t rate);

/* How loud member_id was lately, 0 to 1, for a meter. Any thread. */
UPLINK_API float uplink_call_speaker_level(uplink_client *client, uplink_space space, const char *member_id);

/* Testing: plays this client's own microphone back as a speaker with this client's own id (stubbed voice's way to be heard). */
UPLINK_API uplink_result uplink_call_set_loopback(uplink_client *client, uplink_space space, int on);

#ifdef __cplusplus
}
#endif

#endif /* UPLINK_H */
