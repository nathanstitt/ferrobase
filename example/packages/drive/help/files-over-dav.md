---
title: Files over WebDAV
summary: How to open your drive in Finder or DAVx5
tags: [drive, webdav, dav]
order: 1
---
The folders and files of the drive are also a WebDAV server. A WebDAV client shows the same rows as this app.

The address of the drive is `https://{{server-host}}/drive/`. The address `https://{{server-host}}/dav/` also works: it shows all the WebDAV folders of the server, and the drive is in it.

To sign in, use your sign-in name (your email address or your user name) and one of these passwords:

- The password of your account.
- An app password. Make one app password for each device. When you lose a device, delete its app password, and your account password stays the same.

## Finder (macOS)

1. In Finder, select **Go** > **Connect to Server** (⌘K).
2. Type `https://{{server-host}}/drive/`, then select **Connect**.
3. Select **Registered User**. Type your sign-in name and your password, then select **Connect**.

The drive opens as a disk in the Finder sidebar.

## DAVx5 (Android)

DAVx5 adds files in its own screen. An account of DAVx5 finds only calendars and address books.

1. In DAVx5, open the menu and select **WebDAV mounts**.
2. Select the add button (**+**).
3. Type the URL `https://{{server-host}}/drive/`, your sign-in name and your password, then select **Add mount**.

The drive then shows in the Android file picker, below DAVx5.

## What you see

- Your own folders, and the folders and files of other users that you have access to.
- A file or folder that is in the trash is not shown.
- In a folder that you can only read, you cannot change, add or delete files.
