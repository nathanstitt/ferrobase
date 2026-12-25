---
title: Calendars over CalDAV
summary: How to see your calendars in Apple Calendar, Thunderbird or DAVx5
tags: [calendar, caldav, dav]
order: 1
---
The calendars of this app are also a CalDAV server. A CalDAV client shows the same events as this app.

The address of the calendars is `https://{{server-host}}/calendar/`. The address `https://{{server-host}}/dav/` also works: the client finds your calendars from it.

To sign in, use your sign-in name (your email address or your user name) and one of these passwords:

- The password of your account.
- An app password. Make one app password for each device. When you lose a device, delete its app password, and your account password stays the same.

## Apple Calendar (macOS and iOS)

1. On macOS, select **Calendar** > **Add Account** > **Other CalDAV Account**. On iOS, select **Settings** > **Calendar** > **Accounts** > **Add Account** > **Other** > **Add CalDAV Account**.
2. Select the account type **Manual**.
3. Type your sign-in name, your password and the server address `https://{{server-host}}/dav/`, then select **Sign In**.

## Thunderbird

1. In the calendar view, select **New Calendar**, then **On the Network**.
2. Type your sign-in name in **Username** and `https://{{server-host}}/calendar/` in **Location**, then select **Find Calendars**.
3. Type your password when Thunderbird asks for it.
4. Select the calendars to show, then select **Subscribe**.

## DAVx5 (Android)

1. In DAVx5, select the add button (**+**).
2. Select **Login with URL and user name**.
3. Type the URL `https://{{server-host}}/dav/`, your sign-in name and your password, then select **Login**.
4. Select the calendars to sync.

## What you see

- Your own calendars, and the calendars of other users that you have access to.
- In a calendar that you can only read, you cannot add, change or delete events.
- An event or a calendar that is deleted is not shown.
- When you change an event in this app, the client gets the change at its next sync. The client keeps its alarms and its attendees of that event.
- To make a new calendar, use this app or the client. A client cannot make a new calendar when you have 1000 calendars or more. The calendars that you made in this app count too.
