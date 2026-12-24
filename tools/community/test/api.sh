#!/bin/bash
# End-to-end check of the community API against a running server with the seeds loaded and
# ADMIN_KEY=test-admin, BLOCKED_TERMS=foo,bar in .dev.vars: npx wrangler dev --port 8799, then test/api.sh
B=${1:-http://127.0.0.1:8799}
A=11111111-1111-4111-8111-111111111111; C=22222222-2222-4222-8222-222222222222
j() { python3 -c "import sys,json; d=json.load(sys.stdin); print($1)"; }
ok() { if [ "$1" = "$2" ]; then echo "ok   $3"; else echo "FAIL $3: got '$1' want '$2'"; fi; }

ok "$(curl -s "$B/v1/configs?sort=preferred" | j 'len(d["configs"])')" 4 "4 seeds listed"
ok "$(curl -s "$B/v1/configs?sort=match&chip=M5%20Pro&family=10&ram=24" | j 'd["configs"][0]["id"]')" c_m5prorays1 "match puts M5 Pro first on an M5 Pro"
ok "$(curl -s "$B/v1/configs?sort=match&chip=M1%20Max&family=7&ram=32" | j 'd["configs"][0]["id"]')" c_m1max32bal "match puts M1 Max first on an M1 Max"
ok "$(curl -s "$B/v1/configs?sort=match&chip=M2&family=8&ram=16" | j 'd["configs"][0]["hardware"]["ramGB"]')" 16 "any-Mac 16 GB sets first on an M2 16 GB"
ok "$(curl -s "$B/v1/configs?onlyRam=1&ram=16" | j 'len(d["configs"])')" 2 "16 GB filter"

up=$(curl -s -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' \
  -d '{"name":"Air 720p","author":"tester","note":"cool and quiet","fps":31,"hardware":{"chip":"Apple M3","ramGB":16,"macos":"26.2"},"switches":{"WINMAC_OUTPUT":"1280x720","RAYS":"0","WINMAC_GAME_DIR":"Z:\\x"}}')
id=$(echo "$up" | j 'd["id"]')
ok "$(echo "$up" | j 'd["hardware"]["family"], d["dropped"], d["mine"]')" "9 ['WINMAC_GAME_DIR'] True" "upload normalized, game folder dropped"
ok "$(echo "$up" | j 'd["line"]')" "RAYS='0' WINMAC_OUTPUT='1280x720'" "switch line"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' -d '{"name":"Air 720p","hardware":{},"switches":{"WINMAC_OUTPUT":"1280x720","RAYS":"0"}}')" 409 "same switches twice refused"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' -d '{"name":"like foo","switches":{"RAYS":"0"}}')" 422 "blocked word refused"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H 'content-type: application/json' -d '{"name":"anon","switches":{"RAYS":"0"}}')" 400 "upload without install id refused"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' -d '{"name":"evil","switches":{"RAYS":"$(id)"}}')" 422 "shell value refused"

ok "$(curl -s -o /dev/null -w '%{http_code}' -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $A")" 403 "uploader cannot prefer their own"
ok "$(curl -s -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $C" | j 'd["prefers"]')" 1 "prefer counts"
ok "$(curl -s -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $C" | j 'd["prefers"]')" 1 "prefer again by the same install does not count twice"
ok "$(curl -s "$B/v1/configs/$id" -H "x-winmac-install: $C" | j 'd["preferred"], d["mine"]')" "True False" "preferred flag for the preferring install"
ok "$(curl -s "$B/v1/configs?sort=preferred" | j 'd["configs"][0]["id"]')" "$id" "most preferred first"
ok "$(curl -s -X DELETE "$B/v1/configs/$id/prefer" -H "x-winmac-install: $C" | j 'd["prefers"]')" 0 "prefer taken back"
ok "$(curl -s "$B/v1/configs?sort=new" | j 'd["configs"][0]["id"]')" "$id" "newest first"
ok "$(curl -s "$B/v1/configs?mine=1" -H "x-winmac-install: $A" | j 'len(d["configs"])')" 1 "mine lists only own"

ok "$(curl -s -o /dev/null -w '%{http_code}' -X DELETE "$B/v1/configs/$id" -H "x-winmac-install: $C")" 404 "others cannot delete"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/admin/configs/$id" -d '{"hidden":true}')" 401 "admin needs key"
ok "$(curl -s -X POST "$B/v1/admin/configs/$id" -H 'authorization: Bearer test-admin' -d '{"hidden":true}' | j 'd["hidden"]')" True "admin hides"
ok "$(curl -s -o /dev/null -w '%{http_code}' "$B/v1/configs/$id")" 404 "hidden config gone"
curl -s -o /dev/null -X POST "$B/v1/admin/configs/$id" -H 'authorization: Bearer test-admin' -d '{"hidden":false}'
ok "$(curl -s -X POST "$B/v1/configs/$id/report" -H "x-winmac-install: $C" -d '{"reason":"broken"}' | j 'd["reported"]')" True "report accepted"
ok "$(curl -s "$B/v1/admin/reported" -H 'authorization: Bearer test-admin' | j 'd["configs"][0]["reasons"]')" broken "admin sees report reasons"
ok "$(curl -s -X DELETE "$B/v1/configs/$id" -H "x-winmac-install: $A" | j 'd["deleted"]')" "$id" "owner deletes"
ok "$(curl -s -o /dev/null -w '%{http_code}' "$B/")" 200 "browse page served"
