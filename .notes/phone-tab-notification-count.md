# The Phone tab's notification shortcut counts real notifications

## What
The card under the phone's name used to say "N unread messages" with N taken from `status.unread`, and opened the Notifications tab.
It now says "N notifications", N being what the Notifications tab lists, and updates with it.

## How
`gui/src/window.rs`: `visible_notification_count` (the daemon's notifications minus the keys dismissed in this app, the same filter
`refresh_notifications` applies for the tab's badge) and `notification_card_text`; `refresh_phone` uses them, and
`refresh_notifications` calls `refresh_phone` so dismissing or receiving a notification updates the card.

## Why
`status.unread` is the phone's Messages (SMS) unread count, sent once on connect as service 100 `cmd 1018` from service 204
(a session log shows exactly one such frame per session) and never refreshed, so it stayed at the connect-time value, while the card's
link opened the Notifications tab, which was empty. A number that doesn't match the page it opens, and doesn't change, reads as a bug.
`status.unread` itself is unchanged (the Noctalia plugin's message badge still shows it); refreshing it needs a request that is not
known yet (the SMS sync could recompute it from the messages' read flags).
