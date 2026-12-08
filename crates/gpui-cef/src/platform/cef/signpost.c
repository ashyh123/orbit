#include <dispatch/dispatch.h>
#include <os/log.h>
#include <os/signpost.h>
#include <stdbool.h>
#include <stdint.h>

static os_log_t orbit_perf_log(void) {
    static os_log_t log = NULL;
    static dispatch_once_t once_token;
    dispatch_once(&once_token, ^{
        log = os_log_create("io.github.ashyh123.sedna", "perf");
    });
    return log;
}

bool orbit_signpost_enabled(void) {
    return os_signpost_enabled(orbit_perf_log());
}

uint64_t orbit_signpost_id(void) {
    os_log_t log = orbit_perf_log();
    if (!os_signpost_enabled(log)) {
        return 0;
    }
    return (uint64_t)os_signpost_id_generate(log);
}

void orbit_signpost_begin(uint64_t id, const char *name) {
    os_log_t log = orbit_perf_log();
    if (!os_signpost_enabled(log)) {
        return;
    }
    os_signpost_interval_begin(
        log,
        (os_signpost_id_t)id,
        "orbit_perf",
        "%{public}s",
        name ? name : ""
    );
}

void orbit_signpost_end(uint64_t id, const char *name, const char *detail) {
    os_log_t log = orbit_perf_log();
    if (!os_signpost_enabled(log)) {
        return;
    }
    os_signpost_interval_end(
        log,
        (os_signpost_id_t)id,
        "orbit_perf",
        "%{public}s %{public}s",
        name ? name : "",
        detail ? detail : ""
    );
}

void orbit_signpost_event(const char *name, const char *detail) {
    os_log_t log = orbit_perf_log();
    if (!os_signpost_enabled(log)) {
        return;
    }
    os_signpost_event_emit(
        log,
        OS_SIGNPOST_ID_EXCLUSIVE,
        "orbit_perf",
        "%{public}s %{public}s",
        name ? name : "",
        detail ? detail : ""
    );
}
