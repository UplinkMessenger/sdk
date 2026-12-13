/*
 * Two clients on one hub: A makes a voice space, B joins it by its link, both say something, both come into the call,
 * A tries loopback. What the engines do, without an engine.
 *
 *   cargo build -p uplink-ffi
 *   cc ffi/examples/smoke.c -Iffi/include -Ltarget/debug -luplink -o target/smoke && target/smoke ws://127.0.0.1:8811/hub
 *
 * Windows (x64 Native Tools prompt), after cargo build -p uplink-ffi --release:
 *   cl ffi\examples\smoke.c /I ffi\include target\release\uplink.dll.lib /Fe:target\smoke.exe
 *   copy target\release\uplink.dll target\ && target\smoke.exe ws://127.0.0.1:8811/hub
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "uplink.h"
#ifdef _WIN32
#include <windows.h>
static void nap(int ms) { Sleep((DWORD)ms); }
#else
#include <time.h>
static void nap(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}
#endif

static const char *kind(uint32_t t) {
    static const char *names[] = {"none", "connected", "disconnected", "space_joined", "space_failed", "space_left",
                                  "message", "edited", "deleted", "held", "released", "send_failed", "member_joined",
                                  "member_left", "typing", "roster", "call_joined", "call_left", "call_member_joined",
                                  "call_member_left", "call_member", "talking", "call_muted"};
    return t < sizeof names / sizeof *names ? names[t] : "?";
}

static char link_of_a[512];
static int joined_a, joined_b, saw_b_message, call_a;

static void drain(uplink_client *c, const char *who) {
    uplink_event e;
    while (uplink_poll(c, &e)) {
        printf("%s %-18s space=%llu who=%.8s name=%s text=%s flags=%x\n", who, kind(e.type),
               (unsigned long long)e.space, e.member_id, e.name, e.text, e.flags);
        if (e.type == UPLINK_EVENT_SPACE_JOINED) {
            if (who[0] == 'A') {
                strncpy(link_of_a, e.link, sizeof link_of_a - 1);
                joined_a = 1;
            } else {
                joined_b = 1;
            }
        }
        if (e.type == UPLINK_EVENT_MESSAGE && who[0] == 'A' && !(e.flags & UPLINK_FLAG_MINE)) saw_b_message = 1;
        if (e.type == UPLINK_EVENT_CALL_JOINED && who[0] == 'A') call_a = 1;
    }
}

static int wait_for(int *flag, uplink_client *a, uplink_client *b) {
    for (int i = 0; i < 100 && !*flag; i++) {
        drain(a, "A");
        if (b) drain(b, "B");
        nap(50);
    }
    return *flag;
}

int main(int argc, char **argv) {
    const char *url = argc > 1 ? argv[1] : "ws://127.0.0.1:8811/hub";
    printf("abi %u\n", uplink_abi_version());
    char ka[65], kb[65];
    uplink_keys_generate(ka, sizeof ka);
    uplink_keys_generate(kb, sizeof kb);
    uplink_client *a = NULL, *b = NULL;
    if (uplink_client_new(ka, "smoke-a", &a) || uplink_client_new(kb, "smoke-b", &b)) {
        printf("client: %s\n", uplink_last_error());
        return 1;
    }
    uplink_connect(a, url);
    uplink_connect(b, url);
    for (int i = 0; i < 100 && !(uplink_connected(a) && uplink_connected(b)); i++) nap(50);
    drain(a, "A");
    drain(b, "B");
    if (!uplink_connected(a) || !uplink_connected(b)) {
        printf("FAIL: not connected\n");
        return 1;
    }
    uplink_space sa = 0, sb = 0;
    if (uplink_space_create(a, "Smoke lobby", UPLINK_SPACE_VOICE, "Alice", &sa)) {
        printf("create: %s\n", uplink_last_error());
        return 1;
    }
    if (!wait_for(&joined_a, a, NULL)) return printf("FAIL: A not in\n"), 1;
    printf("link %s\n", link_of_a);
    if (uplink_space_join(b, link_of_a, "Bob", &sb)) return printf("join: %s\n", uplink_last_error()), 1;
    if (!wait_for(&joined_b, a, b)) return printf("FAIL: B not in\n"), 1;
    uplink_send(a, sa, "hello from A", NULL);
    uplink_send(b, sb, "hello from B", NULL);
    if (!wait_for(&saw_b_message, a, b)) return printf("FAIL: A never heard B\n"), 1;

    size_t n = uplink_member_count(a, sa);
    for (size_t i = 0; i < n; i++) {
        uplink_member m;
        uplink_member_at(a, sa, i, &m);
        printf("member %.8s %s role=%s flags=%x\n", m.id, m.name, m.role, m.flags);
    }

    uplink_call_join(a, sa, 0);
    uplink_call_join(b, sb, 0);
    if (!wait_for(&call_a, a, b)) return printf("FAIL: A not in the call\n"), 1;
    for (int i = 0; i < 20; i++) {
        drain(a, "A");
        drain(b, "B");
        nap(50);
    }

    /* Loopback: a loud tone in at 44.1 kHz, out at 48 kHz, under A's own id. */
    uplink_call_set_loopback(a, sa, 1);
    float tone[441], out[480];
    for (int i = 0; i < 441; i++) tone[i] = (i % 50 < 25) ? 0.3f : -0.3f;
    uplink_call_push_microphone(a, sa, tone, 441, 44100);
    size_t got = uplink_call_pull_speaker(a, sa, uplink_client_id(a), out, 480, 48000);
    printf("loopback got %zu frames, level %.2f\n", got, uplink_call_speaker_level(a, sa, uplink_client_id(a)));
    drain(a, "A");
    printf("talking %d\n", uplink_call_talking(a, sa, uplink_client_id(a)));

    uplink_call_leave(b, sb);
    for (int i = 0; i < 20; i++) {
        drain(a, "A");
        drain(b, "B");
        nap(50);
    }
    uplink_client_free(a);
    uplink_client_free(b);
    printf(got > 400 ? "OK\n" : "FAIL: loopback\n");
    return got > 400 ? 0 : 1;
}
