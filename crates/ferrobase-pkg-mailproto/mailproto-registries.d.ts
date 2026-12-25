// The registries of the mail package (spec 23). The names of the keys are a public format that apps write.
// The check of `RustPackages::new` reads only the lines of `interface Registries`, which must come after the other types.
declare module 'ferrobase:server' {
    type MailprotoVerdict = 'accept' | 'junk' | 'reject' | 'discard' | 'tempfail'

    /** The input of a filter (spec 23.1). */
    interface MailprotoFilterInput {
        envelope: { from: string; to: string[]; clientAddress: string; helo: string; tls: boolean }
        /**
         * The header fields of the message, by name in lower case. The values of a repeated name are in message order.
         * Each value is unfolded and trimmed. The fields come from the header block that the server received, without
         * the trace block of this server (and without an Authentication-Results field with the name of this server).
         * A name that the message does not have is no key (undefined). At most 64 KiB in all: the fields after the cap
         * are left out.
         */
        headers: Record<string, string[]>
        /** The results of the auth checks after the ARC override of DMARC. */
        auth: Record<string, unknown>
        /**
         * The verdict of the steps before this one, before the thresholds junkScore and rejectScore apply: a high score
         * alone still shows 'accept'.
         */
        verdict: MailprotoVerdict | 'virus'
        score: number
        reasons: string[]
        size: number
        parts: { type: string; name: string; size: number }[]
        /** The first 64 KiB of the body text. */
        text: string
    }

    /** `undefined` changes nothing. A throw, a time-out or a bad result gives `pkg.mailproto.filterFailure`. */
    type MailprotoFilterResult =
        | undefined
        | {
              /** Changes the verdict only when it is stronger: a filter never lowers a verdict, and a virus stays a virus. */
              verdict?: MailprotoVerdict
              /** Replaces the score only when it is higher. */
              score?: number
              /**
               * 1 to 64 characters of `[a-z0-9_]`. The codes of the steps of the chain are refused: `virus`,
               * `header_too_large`, `dmarc_reject`, `dmarc_quarantine`, `dmarc_temperror`, the codes of the built-in heuristics (`no_date`, `no_message_id`,
               * `own_domain_dmarc_fail`, `display_name_address`, `executable_attachment`, `many_recipients`,
               * `ip_link_only`), and each code that starts with `clamav_`, `rspamd_`, `registry_` or `dnsbl_`.
               */
              reason?: string
              /**
               * An enhanced status code, for example `5.7.1`: only with the verdict `reject` (class 5) or `tempfail`
               * (class 4).
               */
              smtpCode?: string
          }

    /** The input of `mailproto.delivered` (spec 23.2). The result is ignored. */
    interface MailprotoDeliveredInput {
        message: string
        mailbox: string
        thread: string
        users: string[]
        verdict: MailprotoVerdict | 'virus'
    }

    /** The input of `mailproto.beforeSend` (spec 23.3). */
    interface MailprotoBeforeSendInput {
        user: string
        identity: string
        from: string
        to: string[]
        cc: string[]
        bcc: string[]
        subject: string
        size: number
        attachments: { type: string; name: string; size: number }[]
        path: 'web' | 'submission' | 'itip' | 'registry'
    }

    /** A throw or a time-out refuses the send. `reason` is 1 to 500 characters. */
    type MailprotoBeforeSendResult = undefined | {} | { refuse: { reason: string } }

    /** The input of `mailproto.extract` (spec 23.4): `bytes` is the base64 of the decoded part. */
    interface MailprotoExtractInput {
        type: string
        name: string
        size: number
        bytes: string
    }

    /** `undefined` when the entry does not read the type. */
    type MailprotoExtractResult = undefined | { text: string }

    interface Registries {
        'mailproto.filters': RegistryFunction<MailprotoFilterInput, MailprotoFilterResult>
        'mailproto.delivered': RegistryFunction<MailprotoDeliveredInput, unknown>
        'mailproto.beforeSend': RegistryFunction<MailprotoBeforeSendInput, MailprotoBeforeSendResult>
        'mailproto.extract': RegistryFunction<MailprotoExtractInput, MailprotoExtractResult>
    }
}
