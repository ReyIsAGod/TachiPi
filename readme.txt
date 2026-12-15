TachiPi - Live TV & M3U guide
=============================

WHAT'S NEW
----------
- A "Live TV" tab in the sidebar.
- Malayalam (ml) extensions now show in Browse > Extensions
  (previously only English/all were listed).
- M3U/M3U8 playlist support.

LIVE TV TAB - ADDING CHANNELS
-----------------------------
Channels come from M3U playlists. There are three ways to add them:

1. Presets (one click, downloaded on demand):
   - "Malayalam (iptv-org)" - Malayalam-language channels from the
     public iptv-org database
     (https://iptv-org.github.io/iptv/languages/mal.m3u)
   - "India (iptv-org)" - all India channels
     (https://iptv-org.github.io/iptv/countries/in.m3u)
   - "News (iptv-org)" - news channels worldwide
     (https://iptv-org.github.io/iptv/categories/news.m3u)

2. Any M3U playlist URL: paste it into the URL box and click
   "Add playlist". Works with any public .m3u/.m3u8 link - for
   example sports/F1 lists published in GitHub IPTV repos.

3. A local file: click "Add file..." and pick a .m3u/.m3u8 file.

Imported channels are saved on this computer (livetv.json next to
the library database) and stay available offline as a list.
"Refresh" re-downloads every URL playlist (file playlists are left
as they are). The x button on a playlist name removes that
playlist and its channels.

WATCHING
--------
Click "Play" on a channel. Playback opens in the mpv player window
(the same player used for anime episodes). If the player is not
installed yet, the first Play starts its download and you may need
to click Play once more after a moment.

Use the search box and the group dropdown (group-title from the
playlist) to narrow thousands of channels down. Channel logos load
lazily while you browse.

ABOUT "livetv-malayalam"
------------------------
The GitHub repo "livetv-malayalam" publishes a CloudStream-format
plugin (EliteStreams .cs3), which TachiPi cannot run - CloudStream
and Aniyomi plugins are different formats. The "Malayalam
(iptv-org)" preset above is the equivalent: the same kind of
Malayalam channel list, delivered as M3U.

MALAYALAM (ml) SUPPORT
----------------------
- Browse > Extensions now lists Malayalam (ml) extensions next to
  English ones (anime/comics/novels), each row shows its language.
- In Browse > Sources, pick "Malayalam" in the language dropdown
  once a Malayalam source is installed.
- Note: salmanbappi's BDIX/Mango Live TV bundles are Bengali (bn),
  not Malayalam, and several point at Bangladesh ISP network
  addresses that only work inside Bangladesh.

TIPS
----
- Stream quality varies per channel and some streams go offline;
  if a channel fails to play, try Refresh (the playlist may have
  updated stream URLs) or a different playlist.
- Because playlists are fetched live, refreshing periodically
  keeps channel URLs current.
- Nothing extra downloads up front: the feature is just code in
  the app; playlists are fetched only when you add them.
