Complete each of the following tasks one by one and cross off each completed one

  
- [x] Most controls in the anime player doesn't work. — **Fixed:** progress ticks no longer rebuild the player DOM every 500 ms (destroyed clicks/seek+volume drags mid-gesture); in-place patching instead, full renders only on shape changes. Rust: one persistent mpv IPC connection with reconnect, session guard vs stale observers, volume/sid/aid/track-list observation, working Sub/Audio pickers, live seek/volume, toasts on pause failure, throttled progress saves.
- [x] Make the loading spinner everywhere white — **Done:** `.spinner` arc is solid white (`#ffffff`) in every theme (soft shadow for readability on ivory), replacing the gold gradient.
- [x] Player needs a fullscreen option — **Done:** Fullscreen button + `F` key; toggles Tauri window fullscreen (embedded mpv host re-layouts) and mpv fullscreen in the standalone fallback; exits on reader close. New `player_toggle_fullscreen` command + permissions.
- [x] The series Page needs a sort by asc or desc option for chapters/ episodes — **Done:** Asc/Desc toggle above the list (stored = newest-first/Desc; Asc reverses display only, indices preserved).
- [x] When an anime is opened for the first time and it's episodes are not yet populated, it shows the (No episodes yet — the running server build has no anime host...) — **Fixed:** misleading server copy removed; plain "No episodes yet." + **Load episodes** button (spinner while loading); real source errors surface as toasts.
- [x] "Start reading" "mark all read" "Reader Paged" "Auto Download new chapters" "search chapters by number" "n chapters" in anime series page — **Fixed:** all six manga-only controls hidden for anime/novels ("Watch" not "Start reading"); manga unchanged.
- [x] Related series dont show for anime — **Fixed:** `parse_anime` hard-coded `related: vec![]`; now parses the synopsis Related section + explicit related GraphQL fields. Test added.
- [x] Group sources tab by comic, light novel, and anime. make the groups collapsible — **Done:** Comics / Light novels / Anime collapsible groups with counts (filtering force-opens groups).
- [x] Extensions tab show the extension server installers and stuff that are already in the settings page, remove those — **Done:** duplicated LN/anime/player setup blocks removed from Browse → Extensions; Settings owns them (hint line added).
- [x] "Load more" in sources sometimes show duplicate entries — **Fixed:** in-flight guard + key+title dedupe on append.
- [x] After scrolling down in extensions tab, you have to scroll back up to be able to go to sources tab — **Fixed:** Browse header (Sources/Extensions) is sticky.
- [x] The anime engine shows "starting"... — **Fixed:** Engine DTO reconciles against a live port probe (answering = Running); start-thread attach path heals Starting; frontend fetches real get_engine_status at boot.
- [x] No back button after selecting a source and scrolling down — **Fixed:** listing header (Back + mode/search) is sticky.
- [x] source "anime:1358941295719324683" cannot be uninstalled from here — **Fixed:** fork-computed sids differ from repo-index ids; uninstall now prefers the live sources list pkg, with trimmed-id + single-install fallbacks; button disables while working.
- [x] Series page for light novels say "paged default"... — **Fixed:** Reader cell is manga-only; anime has no reader selection, novels are continuous text.
- [x] ...animekhor... Unsupported anime extension generation 14.0... — **Fixed (client):** pre-flight lib-16 generation check + friendly gql error mapping. (Lib-14 APK cannot run on the fork; needs a newer extension build.)
- [x] Error: ... No such host is known (anichan.net) — **Fixed:** plain "site couldn't be reached" message naming the host (dead source domain, said plainly).
- [x] ...anihq... Bad type on operand stack — **Fixed:** plain incompatible-extension message (newer build / server update suggested).
- [x] ...anikoto... androidx/preference/PreferenceCategory — **Fixed:** plain AndroidX-Preference-missing message. (All three: fork limits surfaced as raw JVM stacks; TachiPi now explains, no double "failed to install" prefix.)
- [x] Once done test the app. If tests pass, commit changes, do not push or merge — `cargo test --lib`: **77 passed, 0 failed**, 4 ignored; check warning-free; smoke-ui **ALL PASSED**. Committed locally, **not pushed**.
- [x] Run the app — relaunched debug build. Please confirm: player controls + Fullscreen/F, white spinners, Asc/Desc, grouped Sources, sticky tabs/back, engine status.
