#!/usr/bin/env bash
# greetd launcher for noctalia-greeter.
# Deliberately uses the standard state directory /var/lib/noctalia-greeter:
# Noctalia's constrained appearance sync (--sync) requires that location and
# ignores NOCTALIA_GREETER_STATE_DIR, so the state dir must not be redirected
# or desktop -> greeter theme sync silently lands in the wrong place.
exec /usr/bin/noctalia-greeter-session
