---
title: Contacts over CardDAV
summary: How to see your address books in Apple Contacts, Thunderbird or DAVx5
tags: [contacts, carddav, dav]
order: 1
---
The address books of this app are also a CardDAV server. A CardDAV client shows the same cards as this app.

The address of the address books is `https://{{server-host}}/contacts/`. The address `https://{{server-host}}/dav/` also works: the client finds your address books from it.

To sign in, use your sign-in name (your email address or your user name) and one of these passwords:

- The password of your account.
- An app password. Make one app password for each device. When you lose a device, delete its app password, and your account password stays the same.

## Apple Contacts (macOS and iOS)

1. On macOS, select **Contacts** > **Add Account** > **Other Contacts Account**. On iOS, select **Settings** > **Contacts** > **Accounts** > **Add Account** > **Other** > **Add CardDAV Account**.
2. Select the account type **CardDAV** and the setup **Manual**.
3. Type your sign-in name, your password and the server address `https://{{server-host}}/dav/`, then select **Sign In**.

## Thunderbird

1. In the address book view, select **New Address Book**, then **Add CardDAV Address Book**.
2. Type your sign-in name in **Username** and `https://{{server-host}}/contacts/` in **Location**, then select **Continue**.
3. Type your password when Thunderbird asks for it.
4. Select the address books to show, then select **Continue**.

## DAVx5 (Android)

1. In DAVx5, select the add button (**+**).
2. Select **Login with URL and user name**.
3. Type the URL `https://{{server-host}}/dav/`, your sign-in name and your password, then select **Login**.
4. Select the address books to sync.

## What you see

- Your own address books, and the address books of other users that you have access to.
- In an address book that you can only read, you cannot add, change or delete cards.
- A card or an address book that is deleted is not shown.
- A group shows the cards of the same address book that are its members. A client can upload a group only after the cards of its members.
- When you change a card in this app, the client gets the change at its next sync. The client keeps the other values of that card, for example its photo and its other email addresses.
- To make a new address book, use this app or a client that can make one. A client cannot make a new address book when you have 1000 address books or more. The address books that you made in this app count too.
