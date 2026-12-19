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

1. In DAVx5, add an account. Select **Login with URL and user name**.
2. Type the base URL `https://{{server-host}}/dav/`, your sign-in name and your password.
3. Select **Login**. DAVx5 finds the drive.

To open the files on Android, use a file manager that reads the WebDAV mounts of DAVx5.

## What you see

- Your own folders, and the folders and files of other users that you have access to.
- A file or folder that is in the trash is not shown.
- In a folder that you can only read, you cannot change, add or delete files.
