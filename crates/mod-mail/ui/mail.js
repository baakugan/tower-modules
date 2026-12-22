/* mod-mail page (tower-modules/crates/mod-mail, ADR 0022) — the kernel page #mail with tabs.
   Tabs: Overview + Follow-up (zwerk instance only, feature flags), Custom (import → review → preview → send with
   digest), Newsletter (subscriber CSVs, writer, real send with digest + opt-outs) and Sent Out (ledger + provider evidence).
   Plain JS (ADR 0003), DOM via the shell's h(); no inline handlers or <script> (CSP). Strings: the module's own
   DE/EN table below, picked by the app's language (ADR 0018: zwerk German, TriebWerk English). */

const MAIL_T = {
  de: {
    title: 'Mail', 'tab.custom': 'Eigene Mails', 'tab.sent': 'Gesendet',
    'gear': 'Mail-Einstellungen', 'gate.ids': 'Absender-Identitäten', 'gate.ids_hint': 'Von- und Antwort-Adresse pro Identität — die eingebaute Adresse bleibt der Fallback, wenn keine Zeile gesetzt ist.', 'gate.from': 'Von', 'gate.reply': 'Antwort an', 'gate.own': 'Eigene Adressen', 'gate.own_hint': 'Mails von diesen Adressen sind eigene Weiterleitungen — sie bestehen die Absender-Prüfung nie und ihr Anhang wird nie gespeichert. Eine Adresse pro Zeile.', 'gate.trusted': 'Vertrauenswürdige Absender-Domains', 'gate.trusted_hint': 'Anhänge von diesen Domains (und deren Unterdomains) dürfen gespeichert werden. Eine Domain pro Zeile.', 'gate.save': 'Speichern', 'gate.saved': 'Gate-Einstellungen gespeichert',
    'tab.overview': 'Übersicht', 'tab.followup': 'Follow-up', 'tab.newsletter': 'Newsletter',
    'o.intro': 'Übersicht: Kunden und Aufträge aus zwerk, dazu das Versand-Ledger. Kein Spiegel mehr — die Zahlen sind live.',
    'o.clients': 'Kunden', 'o.with_email': 'mit E-Mail', 'o.good': 'good_customer', 'o.mail_sent': 'mail_sent', 'o.ledger': 'Ledger-Zeilen',
    'o.repairs': 'Rückschreiben offen', 'o.last_send': 'letzter Versand', 'o.kinds': 'Art des Auftrags', 'o.years': 'Käufe pro Jahr',
    'o.matrix': 'good_customer × mail_sent', 'o.dups': 'doppelte E-Mails', 'o.queue': 'Eigene Mails', 'o.empty': '(leer)',
    'f.intro': 'Follow-up: eine persönliche Mail pro abgeschlossenem Auftrag, ab 12 Tage nach dem Kauf. Gesendet wird nur über „Jetzt senden“ — es gibt keinen automatischen Lauf.',
    'f.rule': 'Regel', 'f.due': '{n} fällig', 'f.near': '{n} noch nicht fällig', 'f.filter': 'Filter Name / E-Mail / Kunden-Nr …', 'f.csv': 'CSV herunterladen',
    'f.send': 'Jetzt senden', 'f.stop': 'Stopp', 'f.test_to': 'Testmail an', 'f.test': 'Testmail', 'f.limit': 'höchstens {n} pro Lauf (ältester Auftrag zuerst)',
    'f.col.name': 'Name', 'f.col.email': 'E-Mail', 'f.col.no': 'Kunden-Nr.', 'f.col.sale': 'Kauf', 'f.col.days': 'Tage', 'f.col.kinds': 'Art des Auftrags', 'f.col.hand': 'von Hand gesendet',
    'f.copy': 'kopieren', 'f.copied': 'kopiert', 'f.hand_q': 'Follow-up an {name} als von Hand gesendet erfassen? (Ledger + mail_sent)',
    'f.empty': 'Gerade ist kein Follow-up fällig.', 'f.none_match': 'Kein Eintrag passt zum Filter.',
    'f.confirm': 'Bis zu {n} Follow-up-Mail(s) jetzt wirklich senden (älteste zuerst)?', 'f.started': 'Follow-up-Lauf gestartet',
    'f.last': 'letzter Lauf {at}: {sent} gesendet · {failed} fehlgeschlagen · {unknown} unklar · {skipped} übersprungen · {queued} noch offen',
    'f.never': 'noch kein Lauf', 'f.tpl': 'Mailtext', 'f.tpl_hint': 'Erste Zeile ist der Betreff. Platzhalter: {first_name} {last_name} {discount_link} {review_link} {logo}; [[review]]…[[/review]] fällt ohne Bewertungslink weg. Speichern behält die vorige Fassung.',
    'f.tpl_save': 'Vorlage speichern', 'f.preview': 'Vorschau', 'f.variant': 'Vorlage',
    'n.intro': 'Newsletter: Produkte wählen, Briefing schreiben, einen Schreiber starten, Betreff + Text prüfen, dann echtes Senden über Resend — eine Mail pro Adresse an die Kundenliste (oder den Mailchimp-Export, wenn keine hinterlegt ist), jede als Zeile unter „Gesendet“. Jeder Stand bleibt unter „Entwürfe“; beim Tageslimit geht der Versand am nächsten Tag von selbst weiter.',
    'tab.nl_write': 'Erstellen', 'tab.nl_stats': 'Statistik', 'n.stats_intro': 'Statistik: wer den Newsletter bekommt, und was aus den bisherigen Kampagnen wurde. Öffnungen kommen aus den Resend-Ereignissen, die „Gesendet“ prüft.',
    'n.subs': 'Abonnenten', 'n.none': 'Für diese Instanz ist keine Empfängerliste hinterlegt — die Liste ist leer.', 'n.samples': 'Beispiel-Empfänger',
    'n.k_subs': 'Abonnenten', 'n.k_list': 'Empfänger', 'n.k_rate': 'Öffnungsrate', 'n.k_campaigns': 'Kampagnen', 'n.k_last': 'Letzte Kampagne',
    'n.products': '{label}', 'n.p_hint': 'Die gewählten {label} stehen im Newsletter als Raster mit Bild und Eckdaten, zwei pro Zeile; der Schreiber bekommt sie mit dem Briefing. Keine Auswahl ist auch richtig: dann kommt der Newsletter ohne aus.',
    'n.p_search': 'Suchen: Name oder Nummer …', 'n.p_none': 'Keine gewählt — der Newsletter geht ohne sie raus.', 'n.p_count': '{n} gewählt (höchstens {max})', 'n.p_full': 'Höchstens {max}.', 'n.p_remove': 'Aus dem Newsletter nehmen',
    'n.brief': 'Briefing', 'n.brief_ph': 'Worum geht es? Anlass, Ton, was die Leser tun sollen …', 'n.agents': 'Schreiben mit', 'n.no_writer': 'Kein Schreiber konfiguriert.',
    'a.sonnet': 'Claude Sonnet', 'a.opus': 'Claude Opus', 'a.qwen': 'Qwen (lokal)', 'a.sonnet_t': 'Claude Sonnet 5.5 über claude -p (Abo)', 'a.opus_t': 'Claude Opus 5.5 über claude -p (Abo), gründlicher und langsamer', 'a.qwen_t': 'Qwen über Hermes auf dem Tower, wartet in der lokalen Warteschlange',
    'w.running': '{agent} schreibt den Newsletter …', 'w.hint': 'Läuft auf dem Server weiter, auch wenn du die Seite schließt (höchstens 15 Min.). Stopp beendet den Lauf; der Entwurf landet danach im Textfeld.',
    'w.done': 'Fertig: {chars} Zeichen von {agent}{secs}', 'w.applied': 'Der Entwurf steht im Textfeld.', 'w.apply': 'Ins Textfeld übernehmen',
    'w.error': '{agent} ist fehlgeschlagen: {error}', 'w.stopped': 'Gestoppt — kein Entwurf.', 'w.stop': 'Stopp', 'w.stopping': 'Stoppt …', 'w.busy': '✉ Newsletter · {agent}', 'w.notify_ok': 'Newsletter-Entwurf fertig', 'w.notify_err': 'Newsletter-Schreiber fehlgeschlagen', 'w.secs': ' in {n} s', 'w.mins': ' in {n} Min.',
    'n.editor': 'Betreff + Text', 'n.subject': 'Betreff', 'n.chars': '{n} Zeichen', 'n.preview': 'Vorschau (mit Logo, Produkten, Fußzeile und Abmelde-Hinweis)',
    'n.products_line': 'Die Zeile {products} setzt das Produktraster an diese Stelle; ohne sie steht es unter dem Text.',
    'n.send': 'Testen und senden', 'n.send_btn': 'Prüfen und senden', 'n.no_subject': 'Der Betreff fehlt.', 'n.no_text': 'Der Text ist leer.', 'n.brief_empty': 'Das Briefing ist leer.', 'n.test': 'Testmail', 'n.test_ok': 'Testmail an {to} gesendet',
    'n.list': 'Empfänger: {n}', 'n.excl': 'ausgeschlossen: {opted} abgemeldet (lokal) · {blocked} abgemeldet/bereinigt (Mailchimp) · {dup} doppelt · {inv} ungültig',
    'n.confirm': 'Newsletter „{subject}“ jetzt wirklich senden?\n\nVon: {from}\nEmpfänger: {n} (davon {skip} haben genau diesen Newsletter schon — sie werden übersprungen)\nNeu zu senden: {todo}\n\nErste: {first}\n\nEine Mail pro Adresse, 1 s Abstand. Läuft im Hintergrund, Stopp jederzeit.',
    'n.confirm_ok': 'Jetzt senden', 'n.nothing': 'Alle Empfänger haben diesen Newsletter schon.',
    'n.stop': 'Stopp',
    'n.open_rate': 'Kampagnen und Öffnungsrate', 'n.history': '{n} Kampagnen', 'n.rate': 'Öffnungsrate {pct} % ({opened} von {sent}, laut Resend-Ereignissen)',
    'n.unsub': 'Abmeldungen', 'n.unsub_hint': '„Abmelden“-Antworten hier eintragen — diese Adressen bekommen nie wieder einen Newsletter.', 'n.unsub_host': 'Ein bekannter Kunde wird dabei auf „Abgemeldet“ gesetzt; eine unbekannte Adresse kommt in die lokale Sperrliste.', 'n.source': 'Quelle: {s}', 'n.unsub_done_host': '{e}: Kunde abgemeldet', 'n.unsub_add': 'Abmelden', 'n.unsub_rm': 'entfernen', 'n.unsub_none': 'Keine lokalen Abmeldungen.',
    'n.unsub_undo_on': 'Newsletter: {e} abgemeldet', 'n.unsub_undo_rm': 'Newsletter: {e} wieder eingetragen',
    'n.h_when': 'Gestartet', 'n.h_subject': 'Betreff', 'n.h_state': 'Status', 'n.h_sent': 'Gesendet', 'n.h_failed': 'Fehler', 'n.h_opens': 'Öffnungen',
    's.busy': '✉ Newsletter wird gesendet', 's.busy_wait': '✉ Newsletter wartet bis {at}', 's.detail': '{sent} gesendet · {failed} Fehler · {skipped} hatten ihn schon', 's.hint_run': 'Eine Mail pro Sekunde. Der Versand läuft auf dem Server weiter, auch wenn dieses Fenster zu ist.', 's.hint_wait': 'Geht am {at} automatisch weiter.', 's.resume_now': 'Jetzt fortsetzen', 's.resume': 'Fortsetzen (noch {n})', 's.cancel': 'Abbrechen', 's.cancel_q': 'Den wartenden Versand abbrechen? Die restlichen {n} Empfänger bekommen diesen Newsletter dann nicht.', 's.cancel_ok': 'Versand abbrechen', 's.done': 'Fertig: {sent} von {total} gesendet', 's.notify_done': 'Newsletter gesendet', 's.notify_wait': 'Newsletter pausiert bis {at}', 's.daily': 'Heute über Resend: {n} von {limit} Mails · neuer Tag ab {at}', 's.split': 'Heute gehen noch {today} raus, der Rest an den folgenden Tagen.',
    'st.running': 'sendet', 'st.waiting': 'wartet bis {at}', 'st.done': 'fertig', 'st.stopped': 'gestoppt', 'st.error': 'Fehler',
    'd.title': 'Entwürfe', 'd.hint': 'Jeder Text des Schreibers und jeder bearbeitete Stand bleibt hier. „Übernehmen“ setzt einen Entwurf in Betreff, Text und Produkte; der Stand davor bleibt erhalten.', 'd.edit': 'Bearbeitet', 'd.import': 'Übernommen (alte Vorlage)', 'd.working': 'in Bearbeitung', 'd.apply': 'Übernehmen', 'd.delete': 'Löschen', 'd.restore': 'Wiederherstellen', 'd.deleted': 'Entwurf #{id} gelöscht', 'd.applied': 'Entwurf #{id} übernommen', 'd.picked': 'Produktauswahl des Entwurfs übernommen ({n})', 'd.product': '1 Produkt', 'd.products': '{n} Produkte', 'd.more': 'Mehr laden', 'd.saved': 'Entwurf #{id} · gespeichert {time}', 'd.saving': 'speichert …', 'd.save_err': 'Nicht gespeichert: {e}', 'd.none': 'Noch keine Entwürfe.',
    'n.subjects': 'Vorschläge:', 'n.subject_len': '{n} Zeichen', 'n.subject_long': '{n} Zeichen, lang: im Postfach wird der Rest abgeschnitten', 'n.shop': '↗ Shop',
    'c.intro': 'Eigene Mails: JSON-Datei ablegen (oder einfügen) — die Mails landen in einer Warteschlange, die du prüfst, ansiehst und von Hand sendest. Importieren sendet nie etwas. Automationen nutzen dieselbe Schlange über POST /api/m/mail/custom/import oder das MCP-Werkzeug mail_draft.',
    'c.drop': 'JSON-Datei hier ablegen', 'c.or': 'oder', 'c.pick': 'Datei wählen …', 'c.paste': '… oder JSON einfügen:',
    'c.import_paste': 'Eingefügtes JSON importieren', 'c.load_sample': 'Beispiel laden', 'c.download_sample': 'Beispiel herunterladen',
    'c.contract': 'Import-Vertrag', 'c.contract_hint': 'was zu liefern ist (auch unter /api/m/mail/custom/schema)',
    'c.send': 'Jetzt senden', 'c.stop': 'Stopp', 'c.test_to': 'Testmail an', 'c.test': 'Testmail',
    'c.filter': 'Filter Name / Empfänger / ID …', 'c.reload': 'Neu laden',
    'c.col.name': 'Name', 'c.col.to': 'An', 'c.col.subject': 'Betreff', 'c.col.identity': 'Absender', 'c.col.state': 'Status',
    'c.preview': 'Vorschau', 'c.remove': 'Entfernen', 'c.rearm': 'Freigeben', 'c.block': 'Sperren',
    'c.empty': 'Die Warteschlange ist leer. Importiere eine JSON-Datei, um zu beginnen.', 'c.none_match': 'Keine Mail passt zum Filter.',
    'c.tpl': 'Mailtext (Vorlage)', 'c.tpl_hint': 'Erste Zeile ist der Betreff (Subject: …), alles danach der Text. Platzhalter: {first_name}, {last_name}, {email}, {to} und jedes eigene {token} aus placeholders. Jedes Token muss sich auflösen, sonst landet die Zeile in error. Speichern behält die vorige Fassung.',
    'c.tpl_new': 'neuer Vorlagenname', 'c.tpl_save': 'Vorlage speichern', 'c.tpl_saved': 'Vorlage {name} gespeichert',
    'c.tpl_prev': 'vorige Fassung gespeichert ({n} Zeichen)',
    'c.imported': '{i} importiert, {u} aktualisiert, {s} schon gesendet, {x} ungültig',
    'c.pick_rows': 'Wähle mindestens eine bereite Mail aus.', 'c.not_ready': '{id} ist nicht bereit ({state}).',
    'c.confirm': '{n} Mail(s) jetzt wirklich senden an:\n{list}', 'c.started': 'Senden gestartet ({n})',
    'c.run': 'Lauf: {sent} gesendet · {failed} fehlgeschlagen · {unknown} unklar · {blocked} blockiert · {skipped} übersprungen',
    'c.running': 'Sendet …', 'c.stopping': 'Stoppt vor der nächsten Mail …',
    'c.send_off': 'Senden ist auf diesem Server aus ({env}=on fehlt). Import, Vorschau und Gesendet funktionieren.',
    'c.bad_to': 'Bitte eine gültige Testadresse eingeben.', 'c.test_ok': 'Testmail an {to} gesendet', 'c.test_unknown': 'Testmail an {to}: Ergebnis unklar',
    'c.remove_q': 'Mail {id} aus der Warteschlange entfernen?', 'c.removed': '{id} entfernt',
    'c.from': 'Von', 'c.cc': 'Cc', 'c.bcc': 'Bcc', 'c.files': 'Anhänge', 'c.preview_of': 'Vorschau: {id}',
    'state.ready': 'bereit', 'state.sent': 'gesendet', 'state.error': 'Fehler', 'state.total': 'gesamt',
    's.intro': 'Gesendet: jede Mail im Versand-Ledger, neueste zuerst, mit dem, was Resend tatsächlich damit getan hat. Das Ledger heißt nur angenommen; erst das last_event des Anbieters macht daraus zugestellt. „Mit Resend prüfen“ liest nur — es sendet nie erneut.',
    's.show': 'Zeige', 's.all': 'Alle', 's.followup': 'Follow-up', 's.newsletter': 'Newsletter', 's.custom': 'Eigene Mails',
    's.filter': 'Filter Name / E-Mail / Ref …', 's.verify': 'Mit Resend prüfen', 's.verify_off': 'Prüfen ist auf diesem Server aus',
    's.checking': 'prüfe bei Resend …', 's.checked': 'geprüft {c}, frisch {k}, übersprungen {s}', 's.errors': ' · {n} Fehler',
    's.unavailable': 'Anbieter-Abfrage nicht möglich (Schlüssel ohne Leserecht?)',
    's.in_ledger': '{n} Mails im Ledger', 's.showing': 'angezeigt {n}', 's.rows': 'Zeilen {a}–{b} von {n}',
    's.newer': '‹ Neuer', 's.older': 'Älter ›',
    's.col.status': 'Status', 's.col.recipient': 'Empfänger', 's.col.subject': 'Betreff', 's.col.kind': 'Funktion', 's.col.to': 'An',
    's.col.id': 'Resend-ID', 's.col.sent': 'Gesendet', 's.col.check': 'Letzte Prüfung', 's.never': 'nie', 's.repair': 'Rückschreiben offen',
    's.empty': 'Noch nichts gesendet. Zeilen erscheinen, sobald eine Mail im Ledger beansprucht wird.', 's.none_match': 'Keine Mail passt zu diesem Filter.',
  },
  en: {
    title: 'Mail', 'tab.custom': 'Custom', 'tab.sent': 'Sent Out',
    'gear': 'Mail settings', 'gate.ids': 'Sending identities', 'gate.ids_hint': 'From and Reply-To per identity — the built-in address stays the fallback when no row is set.', 'gate.from': 'From', 'gate.reply': 'Reply-To', 'gate.own': 'Own addresses', 'gate.own_hint': 'Mails from these addresses are your own forwards — they never pass the sender check and their attachments are never saved. One address per line.', 'gate.trusted': 'Trusted sender domains', 'gate.trusted_hint': 'Attachments from these domains (and their subdomains) may be saved. One domain per line.', 'gate.save': 'Save', 'gate.saved': 'Gate settings saved',
    'tab.overview': 'Overview', 'tab.followup': 'Follow-up', 'tab.newsletter': 'Newsletter',
    'o.intro': 'Overview: clients and orders from this app plus the send ledger. No mirror any more — the numbers are live.',
    'o.clients': 'Clients', 'o.with_email': 'with e-mail', 'o.good': 'good_customer', 'o.mail_sent': 'mail_sent', 'o.ledger': 'Ledger rows',
    'o.repairs': 'writebacks pending', 'o.last_send': 'last send', 'o.kinds': 'Order kinds', 'o.years': 'Purchases by year',
    'o.matrix': 'good_customer × mail_sent', 'o.dups': 'duplicate e-mails', 'o.queue': 'Custom', 'o.empty': '(empty)',
    'f.intro': 'Follow-up: one personal mail per completed order, 12 days after the sale. Mails go out only from “Send now” — there is no scheduled run.',
    'f.rule': 'Rule', 'f.due': '{n} due', 'f.near': '{n} not yet due', 'f.filter': 'Filter name / e-mail / client no …', 'f.csv': 'Download CSV',
    'f.send': 'Send now', 'f.stop': 'Stop', 'f.test_to': 'Test mail to', 'f.test': 'Test mail', 'f.limit': 'at most {n} per run (oldest order first)',
    'f.col.name': 'Name', 'f.col.email': 'E-mail', 'f.col.no': 'Client no', 'f.col.sale': 'Sale', 'f.col.days': 'Days', 'f.col.kinds': 'Order kinds', 'f.col.hand': 'sent by hand',
    'f.copy': 'copy', 'f.copied': 'copied', 'f.hand_q': 'Record the follow-up to {name} as sent by hand? (ledger + mail_sent)',
    'f.empty': 'No follow-up is due right now.', 'f.none_match': 'Nothing matches the filter.',
    'f.confirm': 'Really send up to {n} follow-up mail(s) now (oldest first)?', 'f.started': 'Follow-up run started',
    'f.last': 'last run {at}: {sent} sent · {failed} failed · {unknown} unknown · {skipped} skipped · {queued} still queued',
    'f.never': 'no run yet', 'f.tpl': 'Mail text', 'f.tpl_hint': 'First line is the subject. Placeholders: {first_name} {last_name} {discount_link} {review_link} {logo}; [[review]]…[[/review]] is dropped without a review link. Saving keeps the previous version.',
    'f.tpl_save': 'Save template', 'f.preview': 'Preview', 'f.variant': 'Template',
    'n.intro': 'Newsletter: pick products, write a brief, start a writer, check subject + text, then a real send through Resend — one mail per address to the host contact list (or the Mailchimp export when there is none), each one a row under “Sent Out”. Every state stays under “Drafts”; at the daily limit the send continues the next day by itself.',
    'tab.nl_write': 'Generate', 'tab.nl_stats': 'Stats', 'n.stats_intro': 'Stats: who gets the newsletter, and how past campaigns did. Opens come from the Resend events that “Sent Out” verifies.',
    'n.subs': 'Subscribers', 'n.none': 'No recipient list is configured for this instance — the list is empty.', 'n.samples': 'Sample recipients',
    'n.k_subs': 'Subscribers', 'n.k_list': 'Recipients', 'n.k_rate': 'Open rate', 'n.k_campaigns': 'Campaigns', 'n.k_last': 'Last campaign',
    'n.products': '{label}', 'n.p_hint': 'The picked {label} appear in the newsletter as a grid with picture and key facts, two per row; the writer gets them with the brief. Picking none is fine too: the newsletter then goes without.',
    'n.p_search': 'Find: name or number …', 'n.p_none': 'None picked — the newsletter goes out without them.', 'n.p_count': '{n} picked (at most {max})', 'n.p_full': 'At most {max}.', 'n.p_remove': 'Take out of the newsletter',
    'n.brief': 'Brief', 'n.brief_ph': 'What is it about? Occasion, tone, what readers should do …', 'n.agents': 'Write with', 'n.no_writer': 'No writer configured.',
    'a.sonnet': 'Claude Sonnet', 'a.opus': 'Claude Opus', 'a.qwen': 'Qwen (local)', 'a.sonnet_t': 'Claude Sonnet 5.5 via claude -p (subscription)', 'a.opus_t': 'Claude Opus 5.5 via claude -p (subscription), more thorough and slower', 'a.qwen_t': 'Qwen via Hermes on the Tower, waits in the local queue',
    'w.running': '{agent} is writing the newsletter …', 'w.hint': 'Keeps running on the server if you close the page (at most 15 min). Stop ends the run; the draft lands in the text box afterwards.',
    'w.done': 'Done: {chars} chars by {agent}{secs}', 'w.applied': 'The draft is in the text box.', 'w.apply': 'Put it in the text box',
    'w.error': '{agent} failed: {error}', 'w.stopped': 'Stopped — no draft.', 'w.stop': 'Stop', 'w.stopping': 'Stopping …', 'w.busy': '✉ Newsletter · {agent}', 'w.notify_ok': 'Newsletter draft ready', 'w.notify_err': 'Newsletter writer failed', 'w.secs': ' in {n} s', 'w.mins': ' in {n} min',
    'n.editor': 'Subject + text', 'n.subject': 'Subject', 'n.chars': '{n} chars', 'n.preview': 'Preview (with logo, products, footer and opt-out note)',
    'n.products_line': 'The line {products} puts the product grid there; without it the grid follows the text.',
    'n.send': 'Test and send', 'n.send_btn': 'Check and send', 'n.no_subject': 'The subject is missing.', 'n.no_text': 'The text is empty.', 'n.brief_empty': 'The brief is empty.', 'n.test': 'Test mail', 'n.test_ok': 'Test mail sent to {to}',
    'n.list': 'Recipients: {n}', 'n.excl': 'excluded: {opted} opted out (local) · {blocked} unsubscribed/cleaned (Mailchimp) · {dup} duplicate · {inv} invalid',
    'n.confirm': 'Really send the newsletter “{subject}” now?\n\nFrom: {from}\nRecipients: {n} ({skip} already got exactly this newsletter — they are skipped)\nNew sends: {todo}\n\nFirst: {first}\n\nOne mail per address, 1 s apart. Runs in the background, Stop at any time.',
    'n.confirm_ok': 'Send now', 'n.nothing': 'Every recipient already got this newsletter.',
    'n.stop': 'Stop',
    'n.open_rate': 'Campaigns and open rate', 'n.history': '{n} campaigns', 'n.rate': 'Open rate {pct} % ({opened} of {sent}, from Resend events)',
    'n.unsub': 'Opt-outs', 'n.unsub_hint': 'Enter “unsubscribe” replies here — these addresses never get a newsletter again.', 'n.unsub_host': 'A known contact is marked unsubscribed in the host list; an unknown address goes to the local block list.', 'n.source': 'Source: {s}', 'n.unsub_done_host': '{e}: contact unsubscribed', 'n.unsub_add': 'Opt out', 'n.unsub_rm': 'remove', 'n.unsub_none': 'No local opt-outs.',
    'n.unsub_undo_on': 'Newsletter: {e} unsubscribed', 'n.unsub_undo_rm': 'Newsletter: {e} re-added',
    'n.h_when': 'Started', 'n.h_subject': 'Subject', 'n.h_state': 'State', 'n.h_sent': 'Sent', 'n.h_failed': 'Failed', 'n.h_opens': 'Opens',
    's.busy': '✉ Sending newsletter', 's.busy_wait': '✉ Newsletter waits until {at}', 's.detail': '{sent} sent · {failed} failed · {skipped} already had it', 's.hint_run': 'One mail per second. The send keeps running on the server when this window is closed.', 's.hint_wait': 'Continues automatically on {at}.', 's.resume_now': 'Resume now', 's.resume': 'Resume ({n} left)', 's.cancel': 'Cancel', 's.cancel_q': 'Cancel the waiting send? The remaining {n} recipients will not get this newsletter.', 's.cancel_ok': 'Cancel send', 's.done': 'Done: {sent} of {total} sent', 's.notify_done': 'Newsletter sent', 's.notify_wait': 'Newsletter paused until {at}', 's.daily': 'Today via Resend: {n} of {limit} mails · new day from {at}', 's.split': '{today} go out today, the rest on the following days.',
    'st.running': 'sending', 'st.waiting': 'waiting until {at}', 'st.done': 'done', 'st.stopped': 'stopped', 'st.error': 'error',
    'd.title': 'Drafts', 'd.hint': 'Every writer text and every edited state stays here. "Use" puts a draft into subject, text and products; the previous state is kept.', 'd.edit': 'Edited', 'd.import': 'Imported (old template)', 'd.working': 'being edited', 'd.apply': 'Use', 'd.delete': 'Delete', 'd.restore': 'Restore', 'd.deleted': 'Draft #{id} deleted', 'd.applied': 'Draft #{id} in use', 'd.picked': 'Product pick of the draft taken over ({n})', 'd.product': '1 product', 'd.products': '{n} products', 'd.more': 'Load more', 'd.saved': 'Draft #{id} · saved {time}', 'd.saving': 'saving …', 'd.save_err': 'Not saved: {e}', 'd.none': 'No drafts yet.',
    'n.subjects': 'Suggestions:', 'n.subject_len': '{n} characters', 'n.subject_long': '{n} characters, long: inboxes cut the rest', 'n.shop': '↗ Shop',
    'c.intro': 'Custom — bring your own mails. Drop a JSON file (or paste it) and the mails land in a queue you review, preview and send by hand. Importing never sends anything. Automations use the same queue through POST /api/m/mail/custom/import or the MCP tool mail_draft.',
    'c.drop': 'Drop a JSON file here', 'c.or': 'or', 'c.pick': 'Choose file…', 'c.paste': '…or paste JSON:',
    'c.import_paste': 'Import pasted JSON', 'c.load_sample': 'Load sample', 'c.download_sample': 'Download sample',
    'c.contract': 'Import contract', 'c.contract_hint': 'what to supply (also at /api/m/mail/custom/schema)',
    'c.send': 'Send now', 'c.stop': 'Stop', 'c.test_to': 'Test mail to', 'c.test': 'Test mail',
    'c.filter': 'Filter name / recipient / id …', 'c.reload': 'Reload queue',
    'c.col.name': 'Name', 'c.col.to': 'To', 'c.col.subject': 'Subject', 'c.col.identity': 'Identity', 'c.col.state': 'State',
    'c.preview': 'Preview', 'c.remove': 'Remove', 'c.rearm': 'Re-arm', 'c.block': 'Block',
    'c.empty': 'The queue is empty. Import a JSON file to start.', 'c.none_match': 'No mail matches the filter.',
    'c.tpl': 'Mail text (template)', 'c.tpl_hint': 'First line is the subject (Subject: …), everything after it the body. Placeholders: {first_name}, {last_name}, {email}, {to}, plus any custom {token} supplied per mail in placeholders. Every token must resolve, or the row lands in error. Saving keeps the previous version.',
    'c.tpl_new': 'new template name', 'c.tpl_save': 'Save template', 'c.tpl_saved': 'Template {name} saved',
    'c.tpl_prev': 'previous version kept ({n} chars)',
    'c.imported': '{i} imported, {u} updated, {s} already sent, {x} invalid',
    'c.pick_rows': 'Select at least one ready mail.', 'c.not_ready': '{id} is not ready ({state}).',
    'c.confirm': 'Really send {n} mail(s) now to:\n{list}', 'c.started': 'Send started ({n})',
    'c.run': 'Run: {sent} sent · {failed} failed · {unknown} unknown · {blocked} blocked · {skipped} skipped',
    'c.running': 'Sending…', 'c.stopping': 'Stopping before the next mail…',
    'c.send_off': 'Sending is off on this server ({env}=on is not set). Import, preview and Sent Out work.',
    'c.bad_to': 'Enter a valid test address.', 'c.test_ok': 'Test mail sent to {to}', 'c.test_unknown': 'Test mail to {to}: outcome unknown',
    'c.remove_q': 'Remove mail {id} from the queue?', 'c.removed': '{id} removed',
    'c.from': 'From', 'c.cc': 'Cc', 'c.bcc': 'Bcc', 'c.files': 'Attachments', 'c.preview_of': 'Preview: {id}',
    'state.ready': 'ready', 'state.sent': 'sent', 'state.error': 'error', 'state.total': 'total',
    's.intro': 'Sent Out — every mail in the send ledger, newest first, with what Resend actually did with it. The ledger means a mail was accepted; only the provider\'s own last_event upgrades that to delivered. “Verify with Resend” only reads — it never re-sends anything.',
    's.show': 'Show', 's.all': 'All', 's.followup': 'Follow-up', 's.newsletter': 'Newsletter', 's.custom': 'Custom',
    's.filter': 'Filter name / e-mail / ref …', 's.verify': 'Verify with Resend', 's.verify_off': 'Provider checks are off on this server',
    's.checking': 'checking Resend …', 's.checked': 'checked {c}, cached {k}, skipped {s}', 's.errors': ' · {n} error(s)',
    's.unavailable': 'provider lookup unavailable (key has no read scope?)',
    's.in_ledger': '{n} mails in ledger', 's.showing': 'showing {n}', 's.rows': 'rows {a}–{b} of {n}',
    's.newer': '‹ Newer', 's.older': 'Older ›',
    's.col.status': 'Status', 's.col.recipient': 'Recipient', 's.col.subject': 'Subject', 's.col.kind': 'Functionality', 's.col.to': 'To',
    's.col.id': 'Resend id', 's.col.sent': 'Sent', 's.col.check': 'Last check', 's.never': 'never', 's.repair': 'writeback pending',
    's.empty': 'Nothing has been sent yet. Rows appear the moment a mail is claimed in the ledger.', 's.none_match': 'No mail matches this filter.',
  },
};
function mt(key, vars) {
  let lang; try { lang = S.lang; } catch { /* before boot */ }
  lang = lang || document.documentElement.lang || 'en';
  const s = (MAIL_T[lang] || MAIL_T.en)[key] ?? MAIL_T.en[key] ?? key;
  return vars ? s.replace(/\{(\w+)\}/g, (_, v) => vars[v] ?? `{${v}}`) : s;
}

const MAIL_API = '/api/m/mail';
const ML = { tab: null, sub: 'write', cfg: null, queue: null, sel: new Set(), q: '', so: { category: 'all', q: '', offset: 0, limit: 50 }, poll: null, soPoll: null, tpl: 'default' };

/* Address: '#mail&tab=<tab>', the newsletter's Statistik sub page adds '&sub=stats' (Erstellen is its base). */
const mlAddr = () => `#mail&tab=${ML.tab}${ML.tab === 'newsletter' && ML.sub === 'stats' ? '&sub=stats' : ''}`;
zw.pages.mail = { title: mt('title'), icon: '✉️', show: showMail, gear: mlGear, addr: () => (ML.tab ? mlAddr() : '#mail'),
  // the newsletter's sub page after the header: ✉ Mail › Newsletter › Statistik
  crumbs: () => ML.tab === 'newsletter' ? [{ t: mt('tab.newsletter'), href: '#mail&tab=newsletter' }, { t: mt(ML.sub === 'stats' ? 'tab.nl_stats' : 'tab.nl_write'), cur: true }] : [] };

/* ── shared bits ──────────────────────────────────────────────────────────────────────────────── */
/* The page's look is the Start page's (app.css): .scroll box, .wk-sg section headings, .start grid of .scard cards.
   Only what the kernel has no class for lives here (one injected <style>; style-src 'unsafe-inline' allows it). */
const MAIL_CSS = `
.mail-p{max-width:820px;margin:4px 0 12px;color:var(--muted)}
.mail-row{display:flex;gap:8px;align-items:center;flex-wrap:wrap;margin:10px 0}
.mail-hint{color:var(--muted);font-size:var(--fs-sm)}
.mail-tbl{border-collapse:collapse;width:100%;font-size:var(--fs-sm)}
.mail-tbl th{padding:4px 8px;text-align:left;border-bottom:1px solid var(--line-strong);font-weight:600;white-space:nowrap}
.mail-tbl td{padding:4px 8px;border-bottom:1px solid var(--line);vertical-align:top}
.mail-sec{margin:22px 0 0;max-width:820px}
.mail-sec.wide{max-width:none}
.mail-sec>.wk-sg{margin:0 0 8px;padding-bottom:4px;border-bottom:1px solid var(--line)}
.mail-steps{counter-reset:mail-step}
.mail-steps>.mail-sec>.wk-sg::before{counter-increment:mail-step;content:counter(mail-step) " · "}
.mail-cards.start{padding:0;margin:8px 0 4px}
.mail-cards .scard{cursor:default}
.mail-cards .scard:hover{border-color:var(--line);background:var(--surface)}
.mail-cards .scard .n{font-size:var(--fs-xl);font-weight:600}
.mail-feat{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px;margin:8px 0}
.mail-feat[hidden]{display:none}
.mail-feat .scard{align-items:flex-start;cursor:default}
.mail-feat .scard:hover{border-color:var(--line);background:var(--surface)}
.mail-feat img,.mail-feat .mail-noimg{width:96px;height:96px;object-fit:cover;flex:none;border:1px solid var(--line);border-radius:var(--radius);background:var(--well)}
.mail-feat .nm{white-space:normal;font-weight:600}
.mail-pickwrap{display:grid;grid-template-columns:300px minmax(0,1fr);gap:14px;align-items:start;max-width:1100px}
.mail-pickwrap>.zw-select{height:440px;border-right:1px solid var(--line);padding-right:12px}
.mail-brief{width:100%;height:110px}
.mail-sec .zw-prog{margin:4px 0 8px}
#tabs .tab.mail-sub .nm::before{content:"› ";color:var(--muted)}
.mail-draft{display:flex;gap:8px;align-items:center;padding:6px 8px;border:1px solid var(--line);border-radius:var(--radius);background:var(--surface);font-size:var(--fs-sm);cursor:pointer}
.mail-draft:hover{border-color:var(--accent)}
.mail-draft.working{border-color:var(--accent);background:var(--well)}
.mail-draft.trash{opacity:.6}
.mail-draft .grow{min-width:0}
.mail-draft .nm{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
@media (max-width:760px){.mail-pickwrap{grid-template-columns:minmax(0,1fr)}.mail-pickwrap>.zw-select{border-right:0;padding-right:0;height:320px}.mail-feat{grid-template-columns:minmax(0,1fr)}}
`;
function mlCss() {
  if (document.getElementById('mail-css')) return;
  const st = h('style', { id: 'mail-css' }); st.textContent = MAIL_CSS; document.head.append(st);
}
const mlTd = (...k) => h('td', {}, ...k);
const mlTable = (heads, rows) => h('table', { class: 'mail-tbl' }, h('thead', {}, h('tr', {}, heads.map(k => h('th', {}, k)))), h('tbody', {}, rows));
const mlRow = (...k) => h('div', { class: 'mail-row' }, ...k);
const mlHint = (...k) => h('span', { class: 'mail-hint' }, ...k);
const mlP = txt => h('p', { class: 'mail-p' }, txt);
const mlH = txt => h('div', { class: 'wk-sg', style: 'margin-top:22px' }, txt);
/** One section of a page: the Start page's .wk-sg heading, then its body. Inside .mail-steps it gets its number. */
const mlSec = (title, ...k) => h('section', { class: 'mail-sec' }, h('div', { class: 'wk-sg' }, title), ...k);
/** A figure card in the Start page's look (.start grid of .scard): icon, label, sub line, the number. */
const mlStat = (icon, label, value, sub) => h('div', { class: 'scard' }, h('span', { class: 'ic' }, icon),
  h('div', { class: 'grow' }, h('div', { class: 'nm' }, label), sub ? h('div', { class: 'muted small', title: sub }, sub) : null), h('span', { class: 'n' }, String(value ?? '—')));
const mlCards = (...cards) => h('div', { class: 'start mail-cards' }, ...cards);
const mlValid = a => /^[^@\s<>,;]+@[^@\s<>,;]+\.[A-Za-z]{2,}$/.test((a || '').trim());
const mlWhen = s => String(s || '').replace('T', ' ').slice(0, 16);

function mlStopPolls() { clearTimeout(ML.poll); ML.poll = null; clearInterval(ML.soPoll); ML.soPoll = null; clearTimeout(ML.nlPoll); ML.nlPoll = null; }

/* The page-header gear (kernel hook: zw.pages.mail.gear, dispatched in app.js): the sending identities (From /
   Reply-To per identity key) and the attachment-gate lists of ADR 0035 §10 (own addresses, trusted sender
   domains), all stored as mail_setting rows; the compiled-in values stay the fallback. */
async function mlGear() {
  let g;
  try { g = await api(`${MAIL_API}/gate`); } catch (e) { return fail(e); }
  const inp = 'width:100%;box-sizing:border-box;font:inherit;font-size:var(--fs-sm);padding:6px 8px;border:1px solid var(--line-strong);background:var(--bg);color:var(--fg)';
  const ta = v => h('textarea', { rows: 6, spellcheck: 'false', style: `${inp};resize:vertical` }, v);
  const own = ta((g.own || []).join('\n'));
  const tr = ta((g.trusted || []).join('\n'));
  const ids = (ML.cfg && ML.cfg.identities) || [];
  const fromIn = [], replyIn = [];
  const idRows = ids.map(i => {
    const f = h('input', { type: 'text', value: i.from || '', style: inp });
    const r = h('input', { type: 'text', value: i.reply_to || '', style: inp });
    fromIn.push(f); replyIn.push(r);
    return h('div', { style: 'margin:8px 0' },
      h('div', { class: 'muted', style: 'font-size:var(--fs-sm);margin-bottom:2px' }, i.key),
      h('label', { style: 'display:block;margin:4px 0 2px' }, mt('gate.from')), f,
      h('label', { style: 'display:block;margin:4px 0 2px' }, mt('gate.reply')), r);
  });
  const prev = document.activeElement;
  const done = () => { document.removeEventListener('keydown', kd, true); bg.remove(); prev?.focus?.(); };
  const kd = e => { if (e.key === 'Escape') { e.preventDefault(); e.stopImmediatePropagation(); done(); } };
  const save = h('button', { class: 'btn primary', onclick: async () => {
    const lines = t => t.value.split('\n').map(s => s.trim()).filter(Boolean);
    const body = { own: lines(own), trusted: lines(tr), identities: ids.map((i, x) => ({ key: i.key, from: fromIn[x].value.trim(), reply_to: replyIn[x].value.trim() || null })) };
    try { await api(`${MAIL_API}/gate`, { body }); toast(mt('gate.saved'), 'ok'); done(); }
    catch (e) { fail(e); }
  } }, mt('gate.save'));
  const bg = h('div', { class: 'ask-bg', onclick: e => { if (e.target === bg) done(); } },
    h('div', { class: 'ask', role: 'dialog', 'aria-modal': 'true', 'aria-label': mt('gear') },
      h('h3', { style: 'margin:0 0 6px;font-size:1em' }, mt('gear')),
      h('label', { style: 'display:block;margin:10px 0 4px;font-weight:600' }, mt('gate.ids')), ...idRows,
      h('p', { class: 'muted', style: 'margin:4px 0 10px;font-size:var(--fs-sm)' }, mt('gate.ids_hint')),
      h('label', { style: 'display:block;margin:10px 0 4px;font-weight:600' }, mt('gate.own')), own,
      h('p', { class: 'muted', style: 'margin:4px 0 10px;font-size:var(--fs-sm)' }, mt('gate.own_hint')),
      h('label', { style: 'display:block;margin:10px 0 4px;font-weight:600' }, mt('gate.trusted')), tr,
      h('p', { class: 'muted', style: 'margin:4px 0 12px;font-size:var(--fs-sm)' }, mt('gate.trusted_hint')),
      h('div', { class: 'ask-btns' }, h('button', { class: 'btn', onclick: done }, t('cancel')), save)));
  document.addEventListener('keydown', kd, true);
  document.body.append(bg); (fromIn[0] || own).focus();
}

async function showMail() {
  if (S.detail || $('#detail').classList.contains('open')) hideDetail();
  S.review = true; S.page = 'mail'; S.start = false; S.hist = false; S.doc = null; renderSide();
  pageHash('#mail');
  pageTitle('mail'); $('#bar').innerHTML = ''; $('#selbar').classList.remove('on'); $('#gear').hidden = false; $('#gear').removeAttribute('data-t'); $('#gear').title = mt('gear');
  mlCss();
  const v = $('#view'); v.innerHTML = ''; v.append(waitBox());
  ML.loading = true;
  ML.cfg = await api(`${MAIL_API}/config`).catch(fail);
  ML.loading = false;
  if (!ML.cfg || !(S.review && S.page === 'mail')) return;
  const [tab, sub] = mlFromHash();
  mlOpen(tab || ML.tab, tab ? sub : ML.sub, false);
}

/** [tab, sub] of a '#mail&tab=…&sub=…' address (nulls when it names none). */
function mlFromHash() {
  if (!/^#mail(&|$)/.test(location.hash)) return [null, null];
  const q = new URLSearchParams(location.hash.slice(1));
  return [q.get('tab'), q.get('sub')];
}
// the kernel only calls show() when another page was open; a tab, sub page or crumb address on this page is ours
addEventListener('hashchange', () => {
  if (!(S.review && S.page === 'mail') || ML.loading || !ML.cfg) return;
  const [tab, sub] = mlFromHash();
  if (tab && (tab !== ML.tab || (sub === 'stats' ? 'stats' : 'write') !== ML.sub)) mlOpen(tab, sub, false);
});

function mlTabList() {
  const f = (ML.cfg && ML.cfg.features) || {};
  return [f.overview && ['overview', mt('tab.overview')], f.followup && ['followup', mt('tab.followup')], ['custom', mt('tab.custom')],
    f.newsletter && ['newsletter', mt('tab.newsletter')], ['sent', mt('tab.sent')]].filter(Boolean);
}

/** The header tabs; the open Newsletter tab is followed by its sub pages „› Erstellen“ „› Statistik“. */
function mlTabs() {
  const tab = (id, sub, label, cls = '') => {
    const on = ML.tab === id && (!sub || ML.sub === sub);
    const href = `#mail&tab=${id}${sub === 'stats' ? '&sub=stats' : ''}`;
    return h('div', { class: `tab ${cls} ${on ? 'on' : ''}`, 'data-tab': id, 'data-href': href, onclick: () => mlOpen(id, sub || ML.sub, true) }, h('span', { class: 'nm' }, label));
  };
  const out = [];
  for (const [id, label] of mlTabList()) {
    out.push(tab(id, null, label));
    if (id === 'newsletter' && ML.tab === id) out.push(tab(id, 'write', mt('tab.nl_write'), 'mail-sub'), tab(id, 'stats', mt('tab.nl_stats'), 'mail-sub'));
  }
  $('#tabs').replaceChildren(...out);
}

/** Show tab (+ the newsletter's sub page). `push` = a user step (a history entry, ADR 0045); else the address is replaced. */
function mlOpen(tab, sub, push) {
  const f = ML.cfg.features || {};
  if (!mlTabList().some(([id]) => id === tab)) tab = f.overview ? 'overview' : 'custom';
  ML.tab = tab; ML.sub = sub === 'stats' ? 'stats' : 'write'; mlStopPolls();
  const a = mlAddr();
  if (location.hash !== a) { if (push) history.pushState(null, '', a); else history.replaceState(history.state, '', a); }
  mlTabs(); renderCrumbs();
  const v = $('#view'); v.innerHTML = '';
  const sc = h('div', { class: 'scroll' }); v.append(sc);
  ({ sent: mlSent, overview: mlOverview, followup: mlFollowup, newsletter: mlNewsletter }[tab] || mlCustom)(sc);
}

/* ── Custom ──────────────────────────────────────────────────────────────────────────────────── */
function mlCustom(sc) {
  const status = mlHint(); const importStatus = mlHint();
  const file = h('input', { type: 'file', accept: 'application/json,.json', style: 'display:none' });
  const paste = h('textarea', { class: 'inp', spellcheck: 'false', style: 'width:100%;max-width:820px;height:110px;font:var(--fs-sm)/1.5 var(--font-mono)',
    placeholder: '{"template":"default","mails":[{"id":"a1","name":"Anna Müller","to":"anna@example.com","placeholders":{"gutschein":"ZW-2026-4711"}}]}' });
  const doImport = async text => {
    let payload; try { payload = JSON.parse(text); } catch (e) { toast(`JSON: ${e.message}`, 'err'); return; }
    const r = await api(`${MAIL_API}/custom/import`, { body: payload }).catch(fail); if (!r) return;
    importStatus.textContent = mt('c.imported', { i: r.imported, u: r.updated, s: r.skipped_duplicates, x: (r.invalid || []).length });
    if ((r.invalid || []).length) toast(r.invalid.map(x => `#${x.index}: ${x.error}`).join('\n'), 'warn');
    await mlLoadQueue(body);
  };
  file.onchange = async () => { const f = file.files[0]; if (f) await doImport(await f.text()); file.value = ''; };
  const drop = h('div', { style: 'border:1px dashed var(--line-strong);border-radius:var(--radius);padding:14px;max-width:820px' },
    h('div', {}, h('b', {}, mt('c.drop')), ' ', mlHint(mt('c.or')), ' ', h('button', { class: 'btn sm', onclick: () => file.click() }, mt('c.pick')), file),
    h('div', { class: 'muted', style: 'margin:8px 0 4px;font-size:var(--fs-sm)' }, mt('c.paste')), paste,
    mlRow(h('button', { class: 'btn primary', onclick: () => doImport(paste.value) }, mt('c.import_paste')),
      h('button', { class: 'btn', onclick: async () => { const s = await api(`${MAIL_API}/custom/schema`).catch(fail); if (s) paste.value = JSON.stringify(s.sample, null, 2); } }, mt('c.load_sample')),
      h('a', { class: 'btn', href: `${MAIL_API}/custom/sample.json`, download: 'custom-sample.json' }, mt('c.download_sample')), importStatus));
  drop.addEventListener('dragover', e => { e.preventDefault(); drop.style.borderColor = 'var(--accent)'; });
  drop.addEventListener('dragleave', () => { drop.style.borderColor = ''; });
  drop.addEventListener('drop', async e => { e.preventDefault(); drop.style.borderColor = ''; const f = e.dataTransfer.files[0]; if (f) await doImport(await f.text()); });

  const contract = h('pre', { class: 'mono', style: 'white-space:pre-wrap;font-size:var(--fs-sm);max-width:820px;max-height:360px;overflow:auto;margin:6px 0' });
  const det = h('details', { style: 'margin:12px 0;max-width:820px' }, h('summary', { style: 'cursor:pointer' }, h('b', {}, mt('c.contract')), ' — ', mlHint(mt('c.contract_hint'))), contract);
  det.addEventListener('toggle', async () => {
    if (!det.open || contract.textContent) return;
    const s = await api(`${MAIL_API}/custom/schema`).catch(fail);
    if (s) contract.textContent = JSON.stringify({ payload: s.payload, fields: s.fields, identities: s.identities, notes: s.notes }, null, 2);
  });

  const off = !ML.cfg.send_enabled;
  const sendBtn = h('button', { class: 'btn primary', disabled: off, onclick: () => mlSendOrStop(sendBtn, status, body) }, mt('c.send'));
  const testTo = h('input', { class: 'inp', type: 'email', placeholder: 'test@example.com', style: 'max-width:230px', value: ML.cfg.test_to || '' });
  const testBtn = h('button', { class: 'btn', disabled: off, onclick: () => mlTest({ to: testTo.value, template: ML.tpl }) }, mt('c.test'));
  ML.testTo = testTo;
  const filter = h('input', { class: 'inp', placeholder: mt('c.filter'), style: 'max-width:330px', value: ML.q, oninput: () => { ML.q = filter.value; mlRenderQueue(body); } });
  const legend = h('span', {});
  const body = h('div', {}); body._legend = legend; body._status = status;

  sc.append(mlP(mt('c.intro')), drop, det,
    off ? h('p', { style: 'color:var(--warn);margin:8px 0' }, mt('c.send_off', { env: ML.cfg.send_env })) : null,
    mlRow(sendBtn, mlHint(mt('c.test_to')), testTo, testBtn, status),
    mlRow(filter, legend, h('button', { class: 'btn sm', onclick: () => mlLoadQueue(body) }, mt('c.reload'))),
    body, h('div', { id: 'ml-preview' }), mlTemplateEditor());
  mlLoadQueue(body);
  mlWatchRun(sendBtn, status, body, true);
}

async function mlLoadQueue(body) {
  const r = await api(`${MAIL_API}/custom/queue`).catch(fail); if (!r) return;
  ML.queue = r;
  const ids = new Set(r.rows.map(x => x.id)); for (const id of [...ML.sel]) if (!ids.has(id)) ML.sel.delete(id);
  mlRenderQueue(body);
}

function mlRenderQueue(body) {
  const r = ML.queue; if (!r) return;
  const st = r.stats || {};
  body._legend.innerHTML = '';
  for (const k of ['ready', 'error', 'sent', 'total']) body._legend.append(h('span', { class: 'chip' }, `${mt(`state.${k}`)} `, h('b', {}, String(st[k] || 0))));
  const q = ML.q.trim().toLowerCase();
  const rows = r.rows.filter(x => !q || [x.id, x.name, x.to_email, x.preview_subject].some(s => (s || '').toLowerCase().includes(q)));
  body.innerHTML = '';
  if (!r.rows.length) { body.append(h('div', { class: 'empty-state' }, mt('c.empty'))); return; }
  if (!rows.length) { body.append(h('div', { class: 'empty-state' }, mt('c.none_match'))); return; }
  const tr = rows.map(x => {
    const cb = h('input', { type: 'checkbox', disabled: x.state !== 'ready' });
    cb.checked = ML.sel.has(x.id);
    cb.onchange = () => { if (cb.checked) ML.sel.add(x.id); else ML.sel.delete(x.id); };
    const color = x.state === 'ready' ? 'var(--ok)' : x.state === 'error' ? 'var(--bad)' : 'var(--muted)';
    const stateCell = mlTd(h('b', { style: `color:${color}` }, mt(`state.${x.state}`)),
      (x.errors || []).length && x.state !== 'sent' ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs);max-width:360px' }, x.errors.join('; ')) : null,
      x.note ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs);max-width:360px' }, x.note) : null);
    const acts = mlTd(h('span', { style: 'display:flex;gap:4px;flex-wrap:wrap' },
      h('button', { class: 'btn sm', onclick: () => mlPreview(x.id) }, mt('c.preview')),
      h('button', { class: 'btn sm', disabled: !ML.cfg.send_enabled, onclick: () => mlTest({ to: ML.testTo?.value, id: x.id }) }, mt('c.test')),
      x.state === 'error' ? h('button', { class: 'btn sm', onclick: () => mlAct(x.id, 'ready', body) }, mt('c.rearm')) : null,
      x.state === 'ready' ? h('button', { class: 'btn sm', onclick: () => mlAct(x.id, 'error', body) }, mt('c.block')) : null,
      h('button', { class: 'btn sm danger', onclick: async () => { if (await ask(mt('c.remove_q', { id: x.id }), mt('c.remove'))) mlAct(x.id, 'remove', body); } }, mt('c.remove'))));
    const row = h('tr', { style: x.state === 'ready' ? 'cursor:pointer' : '', 'data-q': qPay({ k: 'token', t: `@${M.app?.name || ''}/mail:${x.id}` }) }, mlTd(cb), mlTd(x.name || '—', h('div', { class: 'muted mono', style: 'font-size:var(--fs-xs)' }, x.id)),
      mlTd(x.to_email, x.cc ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs)' }, `cc ${x.cc}`) : null, x.bcc ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs)' }, `bcc ${x.bcc}`) : null),
      mlTd(x.preview_subject || h('span', { class: 'muted' }, '—'), (x.attachments || []).length ? h('div', { class: 'muted', style: 'font-size:var(--fs-xs)' }, `📎 ${x.attachments.map(a => a.filename).join(', ')}`) : null),
      mlTd(x.identity || ''), stateCell, acts);
    // whole row toggles the checkbox (dev-guide); buttons and inputs keep their own action
    row.addEventListener('click', e => { if (e.target.closest('input, button, a') || cb.disabled) return; cb.click(); });
    return row;
  });
  body.append(mlTable(['', mt('c.col.name'), mt('c.col.to'), mt('c.col.subject'), mt('c.col.identity'), mt('c.col.state'), ''], tr));
}

async function mlAct(id, action, body) {
  const r = await api(`${MAIL_API}/custom/row/${encodeURIComponent(id)}`, { body: { action } }).catch(fail); if (!r) return;
  if (action === 'remove') { ML.sel.delete(id); toast(mt('c.removed', { id })); }
  await mlLoadQueue(body);
}

async function mlPreview(id) {
  const box = $('#ml-preview'); if (!box) return;
  const r = await api(`${MAIL_API}/custom/preview?id=${encodeURIComponent(id)}`).catch(fail); if (!r) return;
  box.innerHTML = '';
  const head = (k, v) => v ? h('div', {}, h('span', { class: 'muted', style: 'display:inline-block;width:90px' }, k), v) : null;
  box.append(mlH(mt('c.preview_of', { id })),
    r.ok ? h('div', { style: 'max-width:820px;border-top:1px solid var(--line);border-bottom:1px solid var(--line);padding:8px 0' },
      head(mt('c.from'), r.identity), head(mt('c.col.to'), r.to), head(mt('c.cc'), r.cc), head(mt('c.bcc'), r.bcc),
      head(mt('c.files'), (r.attachments || []).map(a => a.filename).join(', ')),
      head(mt('c.col.subject'), h('b', {}, r.subject)),
      h('pre', { style: 'white-space:pre-wrap;font:var(--fs-sm2)/1.55 var(--font-sans, inherit);margin:10px 0 0' }, r.text))
      : h('p', { style: 'color:var(--bad)' }, r.error));
  box.scrollIntoView({ behavior: 'smooth', block: 'start' });
}

async function mlTest({ to, id, template }) {
  to = (to || '').trim();
  if (!mlValid(to)) { toast(mt('c.bad_to'), 'warn'); return; }
  const body = { to }; if (id) body.id = id; else if (template) body.template = template;
  const r = await api(`${MAIL_API}/custom/test`, { body }).catch(fail); if (!r) return;
  if (r.ok) toast(mt('c.test_ok', { to })); else toast(r.unknown ? mt('c.test_unknown', { to }) : r.error, r.unknown ? 'warn' : 'err');
}

/* Send now → Stop while the run goes (dev-guide: the start control turns into Stop and really stops it). */
async function mlSendOrStop(btn, status, body) {
  if (btn.dataset.running === '1') {
    await api(`${MAIL_API}/custom/stop`, { body: {} }).catch(fail);
    status.textContent = mt('c.stopping'); return;
  }
  const rows = (ML.queue?.rows || []).filter(x => ML.sel.has(x.id));
  if (!rows.length) { toast(mt('c.pick_rows'), 'warn'); return; }
  const bad = rows.find(x => x.state !== 'ready' || !x.digest);
  if (bad) { toast(mt('c.not_ready', { id: bad.id, state: bad.state }), 'warn'); return; }
  const list = rows.slice(0, 12).map(x => `· ${x.to_email}${x.name ? ` (${x.name})` : ''}`).join('\n') + (rows.length > 12 ? `\n· … +${rows.length - 12}` : '');
  if (!(await ask(mt('c.confirm', { n: rows.length, list }), mt('c.send'), false))) return;
  const r = await api(`${MAIL_API}/custom/send`, { body: { ids: rows.map(x => x.id), digests: Object.fromEntries(rows.map(x => [x.id, x.digest])) } }).catch(async e => { fail(e); await mlLoadQueue(body); });
  if (!r) return;
  toast(mt('c.started', { n: r.count }));
  ML.sel.clear();
  mlWatchRun(btn, status, body, false);
}

/* Poll /custom/status while a run is going; repaint the queue when it ends. */
async function mlWatchRun(btn, status, body, quiet) {
  clearTimeout(ML.poll);
  const s = await fetch(`${MAIL_API}/custom/status`).then(x => (x.ok ? x.json() : null)).catch(() => null);
  if (!btn.isConnected) return;
  const last = s?.last;
  if (s?.running) {
    btn.dataset.running = '1'; btn.disabled = false; btn.textContent = mt('c.stop'); btn.classList.remove('primary'); btn.classList.add('danger');
    if (!status.textContent.startsWith(mt('c.stopping'))) status.textContent = mt('c.running');
    ML.poll = setTimeout(() => mlWatchRun(btn, status, body, false), 1200);
    return;
  }
  const was = btn.dataset.running === '1';
  btn.dataset.running = ''; btn.textContent = mt('c.send'); btn.classList.add('primary'); btn.classList.remove('danger'); btn.disabled = !ML.cfg.send_enabled;
  if (last && (was || quiet)) {
    status.textContent = last.error ? last.error : mt('c.run', { sent: last.sent || 0, failed: last.failed || 0, unknown: last.unknown || 0, blocked: last.blocked || 0, skipped: last.skipped || 0 }) + (s.finished_at ? ` (${s.finished_at.replace('T', ' ')})` : '');
    status.title = (last.results || []).map(x => `${x.status} ${x.to}${x.error ? ` — ${x.error}` : ''}`).join('\n');
  }
  if (was) await mlLoadQueue(body);
}

function mlTemplateEditor() {
  const box = h('div', {});
  const sel = h('select', { class: 'inp', style: 'max-width:220px' });
  const newName = h('input', { class: 'inp', placeholder: mt('c.tpl_new'), style: 'max-width:200px' });
  const hint = mlHint();
  const text = h('textarea', { class: 'inp', spellcheck: 'false', style: 'width:100%;max-width:820px;height:320px;font:var(--fs-sm)/1.55 var(--font-mono)' });
  const saveStatus = mlHint();
  const load = async name => {
    const r = await api(`${MAIL_API}/custom/templates?name=${encodeURIComponent(name || ML.tpl)}`).catch(fail); if (!r) return;
    ML.tpl = r.name;
    sel.innerHTML = ''; for (const n of r.names) sel.append(h('option', { value: n, selected: n === r.name }, n));
    text.value = r.text;
    hint.textContent = r.prev_text ? mt('c.tpl_prev', { n: r.prev_text.length }) : '';
  };
  sel.onchange = () => load(sel.value);
  const save = h('button', { class: 'btn', onclick: async () => {
    const name = newName.value.trim() || sel.value;
    const r = await api(`${MAIL_API}/custom/templates/${encodeURIComponent(name)}`, { body: { name, text: text.value } }).catch(fail); if (!r) return;
    saveStatus.textContent = mt('c.tpl_saved', { name: r.name }); newName.value = ''; await load(r.name);
  } }, mt('c.tpl_save'));
  box.append(mlH(mt('c.tpl')), mlP(mt('c.tpl_hint')), mlRow(sel, newName, hint), text, mlRow(save, saveStatus));
  load(ML.tpl);
  return box;
}

/* ── Sent Out ────────────────────────────────────────────────────────────────────────────────── */
function mlSent(sc) {
  const filters = h('span', { style: 'display:inline-flex;gap:4px;flex-wrap:wrap' });
  const q = h('input', { class: 'inp', placeholder: mt('s.filter'), style: 'max-width:260px', value: ML.so.q });
  let deb; q.oninput = () => { clearTimeout(deb); deb = setTimeout(() => { ML.so.q = q.value; ML.so.offset = 0; mlLoadSent(parts); }, 250); };
  const status = mlHint();
  const verify = h('button', { class: 'btn', disabled: !ML.cfg.verify_enabled, title: ML.cfg.verify_enabled ? '' : mt('s.verify_off'), onclick: async () => {
    verify.disabled = true; status.textContent = mt('s.checking');
    const d = await api(`${MAIL_API}/sent-out/refresh`, { body: { limit: 25 } }).catch(e => { fail(e); return null; });
    verify.disabled = false;
    if (d) status.textContent = d.unavailable ? mt('s.unavailable') : mt('s.checked', { c: d.checked, k: d.cached, s: d.skipped }) + (d.errors ? mt('s.errors', { n: d.errors }) : '');
    mlLoadSent(parts);
  } }, mt('s.verify'));
  const summary = h('div', { style: 'margin:6px 0' });
  const table = h('div', {});
  const prev = h('button', { class: 'btn', onclick: () => { ML.so.offset = Math.max(0, ML.so.offset - ML.so.limit); mlLoadSent(parts); } }, mt('s.newer'));
  const next = h('button', { class: 'btn', onclick: () => { ML.so.offset += ML.so.limit; mlLoadSent(parts); } }, mt('s.older'));
  const page = mlHint();
  const parts = { filters, summary, table, prev, next, page };
  sc.append(mlP(mt('s.intro')), mlRow(mlHint(mt('s.show')), filters, q, verify, status), summary, table, mlRow(prev, next, page));
  mlLoadSent(parts);
  // the server re-checks every 60 s; keep the open tab in step (plain fetch: never a login redirect)
  ML.soPoll = setInterval(() => { if (!sc.isConnected) { mlStopPolls(); return; } if (!document.hidden) mlLoadSent(parts, true); }, 60000);
}

async function mlLoadSent(p, quiet) {
  const qs = new URLSearchParams({ category: ML.so.category, q: ML.so.q, limit: ML.so.limit, offset: ML.so.offset });
  const d = quiet ? await fetch(`${MAIL_API}/sent-out?${qs}`).then(x => (x.ok ? x.json() : null)).catch(() => null) : await api(`${MAIL_API}/sent-out?${qs}`).catch(fail);
  if (!d) return;
  const bc = d.by_category || {}; const total = Object.values(bc).reduce((a, b) => a + b, 0);
  p.filters.innerHTML = '';
  for (const c of ['all', 'followup', 'newsletter', 'custom']) {
    p.filters.append(h('button', { class: `btn sm ${ML.so.category === c ? 'on' : ''}`, onclick: () => { ML.so.category = c; ML.so.offset = 0; mlLoadSent(p); } }, `${mt(`s.${c}`)} `, h('b', {}, String(c === 'all' ? total : bc[c] || 0))));
  }
  p.summary.innerHTML = '';
  p.summary.append(h('span', { class: 'chip' }, mt('s.in_ledger', { n: d.total })));
  const counts = d.by_status_page || {};
  for (const c of Object.keys(counts).sort()) { const m = d.legend[c] || { emoji: '', label: c }; p.summary.append(h('span', { class: 'chip' }, `${m.emoji} ${m.label} `, h('b', {}, String(counts[c])))); }
  p.summary.append(h('span', { class: 'chip' }, mt('s.showing', { n: d.count })));
  p.page.textContent = d.count ? mt('s.rows', { a: d.offset + 1, b: d.offset + d.count, n: d.total }) : '';
  p.prev.disabled = d.offset <= 0; p.next.disabled = d.offset + d.count >= d.total;
  p.table.innerHTML = '';
  if (!d.total && ML.so.category === 'all' && !ML.so.q) { p.table.append(h('div', { class: 'empty-state' }, mt('s.empty'))); return; }
  if (!d.count) { p.table.append(h('div', { class: 'empty-state' }, mt('s.none_match'))); return; }
  const when = s => (s || '').replace('T', ' ');
  p.table.append(mlTable([mt('s.col.status'), mt('s.col.recipient'), mt('s.col.subject'), mt('s.col.kind'), mt('s.col.to'), mt('s.col.id'), mt('s.col.sent'), mt('s.col.check')],
    d.rows.map(r => h('tr', {},
      mlTd(h('b', {}, r.emoji), ' ', r.label, r.repair ? h('div', {}, h('span', { class: 'chip' }, mt('s.repair'))) : null),
      mlTd(r.customer || ''),
      mlTd(r.subject_known ? r.subject : h('span', { class: 'muted' }, r.subject)),
      mlTd(r.category_label),
      mlTd(r.to_email || ''),
      mlTd(r.resend_id ? h('code', { class: 'mono', style: 'font-size:var(--fs-xs)' }, r.resend_id) : h('span', { class: 'muted' }, '—')),
      mlTd(when(r.when)),
      mlTd(r.checked_at ? when(r.checked_at) : h('span', { class: 'muted' }, mt('s.never')),
        r.send_error || r.check_error ? h('div', { style: 'color:var(--bad);font-size:var(--fs-xs)' }, r.send_error || r.check_error) : null)))));
}

/* ── Overview (zwerk) ────────────────────────────────────────────────────────────────────────── */
async function mlOverview(sc) {
  sc.append(mlP(mt('o.intro')));
  const d = await api(`${MAIL_API}/overview`).catch(fail); if (!d) return;
  const c = d.customers || {}; const l = d.ledger || {};
  sc.append(mlCards(mlStat('👥', mt('o.clients'), c.clients), mlStat('📧', mt('o.with_email'), c.with_email), mlStat('★', mt('o.good'), c.good_customer),
    mlStat('✓', mt('o.mail_sent'), c.mail_sent), mlStat('📒', mt('o.ledger'), l.total), mlStat('🛠', mt('o.repairs'), l.pending_repairs),
    mlStat('🕒', mt('o.last_send'), mlWhen(l.last_send).slice(0, 10) || '—', mlWhen(l.last_send).slice(11)), mlStat('📥', mt('o.queue'), (d.queue || {}).total), mlStat('⧉', mt('o.dups'), c.duplicate_emails)));
  const panel = (title, heads, rows) => h('section', { class: 'mail-sec', style: 'flex:1 1 280px;min-width:260px;margin-top:0' }, h('div', { class: 'wk-sg' }, title), mlTable(heads, rows));
  const wrap = h('div', { style: 'display:flex;gap:24px;flex-wrap:wrap;max-width:1100px;margin-top:22px' });
  wrap.append(
    panel(mt('o.kinds'), ['', 'n'], (c.order_kinds || []).map(x => h('tr', {}, mlTd(x.value || mt('o.empty')), mlTd(String(x.n))))),
    panel(mt('o.years'), ['', 'n'], (c.purchases_by_year || []).map(x => h('tr', {}, mlTd(x.year || mt('o.empty')), mlTd(String(x.n))))),
    panel(mt('o.matrix'), ['good_customer', 'mail_sent', 'n'], (c.matrix || []).map(x => h('tr', {}, mlTd(String(x.good_customer)), mlTd(String(x.mail_sent)), mlTd(String(x.n))))));
  sc.append(wrap);
}

/* ── Follow-up (zwerk) ───────────────────────────────────────────────────────────────────────── */
function mlFollowup(sc) {
  const rule = h('div', { class: 'mono', style: 'font-size:var(--fs-sm);max-width:900px;margin:4px 0 10px;padding:8px;border:1px solid var(--line);border-radius:var(--radius)' });
  const counts = h('span', {}); const status = mlHint(); const last = mlHint();
  const off = !ML.cfg.send_enabled;
  const sendBtn = h('button', { class: 'btn primary', disabled: off, onclick: () => mlFuSendOrStop(sendBtn, status, last, body) }, mt('f.send'));
  const testTo = h('input', { class: 'inp', type: 'email', placeholder: 'test@example.com', style: 'max-width:230px', value: ML.cfg.followup_test_to || '' });
  const testBtn = h('button', { class: 'btn', disabled: off, onclick: async () => {
    const to = testTo.value.trim(); if (!mlValid(to)) { toast(mt('c.bad_to'), 'warn'); return; }
    const r = await api(`${MAIL_API}/followup/test`, { body: { to } }).catch(fail); if (!r) return;
    if (r.ok) { ML.cfg.followup_test_to = to; toast(mt('c.test_ok', { to })); } else toast(r.unknown ? mt('c.test_unknown', { to }) : r.error, r.unknown ? 'warn' : 'err');
  } }, mt('f.test'));
  const filter = h('input', { class: 'inp', placeholder: mt('f.filter'), style: 'max-width:300px', value: ML.fq || '' });
  let deb; filter.oninput = () => { clearTimeout(deb); deb = setTimeout(() => { ML.fq = filter.value; mlFuLoad(body); }, 250); };
  const body = h('div', {}); body._rule = rule; body._counts = counts; body._limit = mlHint();
  sc.append(mlP(mt('f.intro')), h('div', {}, h('b', {}, mt('f.rule'))), rule,
    off ? h('p', { style: 'color:var(--warn);margin:8px 0' }, mt('c.send_off', { env: ML.cfg.send_env })) : null,
    mlRow(sendBtn, body._limit, status), mlRow(last), mlRow(mlHint(mt('f.test_to')), testTo, testBtn),
    mlRow(filter, counts, h('a', { class: 'btn sm', href: `${MAIL_API}/followup.csv`, download: '' }, mt('f.csv')), h('button', { class: 'btn sm', onclick: () => mlFuLoad(body) }, mt('c.reload'))),
    body, mlFuTemplateEditor());
  mlFuLoad(body);
  mlFuWatch(sendBtn, status, last, body, true);
}

async function mlFuLoad(body) {
  const d = await api(`${MAIL_API}/followup?q=${encodeURIComponent(ML.fq || '')}`).catch(fail); if (!d) return;
  body._rule.textContent = d.rule;
  body._limit.textContent = mt('f.limit', { n: d.cfg?.daily_limit ?? '?' });
  ML.fuLimit = d.cfg?.daily_limit;
  body._counts.innerHTML = '';
  body._counts.append(h('span', { class: 'chip' }, mt('f.due', { n: d.total })), ' ', h('span', { class: 'chip' }, mt('f.near', { n: d.near_miss })));
  body.innerHTML = '';
  if (!d.total) { body.append(h('div', { class: 'empty-state' }, mt('f.empty'))); return; }
  if (!d.count) { body.append(h('div', { class: 'empty-state' }, mt('f.none_match'))); return; }
  const rows = d.rows.map(r => {
    const hand = h('input', { type: 'checkbox', title: mt('f.col.hand') });
    hand.onchange = async () => {
      if (!(await ask(mt('f.hand_q', { name: r.name || r.email }), mt('f.col.hand')))) { hand.checked = false; return; }
      const x = await api(`${MAIL_API}/followup/manual`, { body: { order_id: r.order_id } }).catch(fail);
      if (x) { toast(x.message); mlFuLoad(body); } else hand.checked = false;
    };
    const copy = h('button', { class: 'btn sm', onclick: async () => { try { await navigator.clipboard.writeText(r.email); toast(mt('f.copied')); } catch { /* no clipboard */ } } }, mt('f.copy'));
    return h('tr', {}, mlTd(hand), mlTd(r.name || '—', h('div', { class: 'muted mono', style: 'font-size:var(--fs-xs)' }, `#${r.order_id}`)),
      mlTd(r.email, ' ', copy), mlTd(r.kunden_nr || ''), mlTd(r.sale_date), mlTd(String(r.days_since)), mlTd((r.order_kinds || []).join(', ')));
  });
  body.append(mlTable([mt('f.col.hand'), mt('f.col.name'), mt('f.col.email'), mt('f.col.no'), mt('f.col.sale'), mt('f.col.days'), mt('f.col.kinds')], rows));
}

async function mlFuSendOrStop(btn, status, last, body) {
  if (btn.dataset.running === '1') { await api(`${MAIL_API}/followup/stop`, { body: {} }).catch(fail); status.textContent = mt('c.stopping'); return; }
  if (!(await ask(mt('f.confirm', { n: ML.fuLimit ?? '?' }), mt('f.send'), false))) return;
  const r = await api(`${MAIL_API}/followup/send`, { body: {} }).catch(fail); if (!r) return;
  toast(mt('f.started'));
  mlFuWatch(btn, status, last, body, false);
}

async function mlFuWatch(btn, status, last, body, quiet) {
  clearTimeout(ML.poll);
  const s = await fetch(`${MAIL_API}/followup/status`).then(x => (x.ok ? x.json() : null)).catch(() => null);
  if (!btn.isConnected) return;
  if (s?.running) {
    btn.dataset.running = '1'; btn.disabled = false; btn.textContent = mt('f.stop'); btn.classList.remove('primary'); btn.classList.add('danger');
    if (!status.textContent.startsWith(mt('c.stopping'))) status.textContent = mt('c.running');
    ML.poll = setTimeout(() => mlFuWatch(btn, status, last, body, false), 1200); return;
  }
  const was = btn.dataset.running === '1';
  btn.dataset.running = ''; btn.textContent = mt('f.send'); btn.classList.add('primary'); btn.classList.remove('danger'); btn.disabled = !ML.cfg.send_enabled;
  status.textContent = '';
  const l = s?.last;
  last.textContent = l ? (l.error ? `${mt('f.never')}: ${l.error}` : mt('f.last', { at: (s.finished_at || '').replace('T', ' '), sent: l.sent || 0, failed: l.failed || 0, unknown: l.unknown || 0, skipped: l.skipped || 0, queued: l.queued || 0 })) : mt('f.never');
  last.title = (l?.results || []).map(x => `${x.status} ${x.name || ''} <${x.email}>${x.error ? ` — ${x.error}` : ''}`).join('\n');
  if (was) await mlFuLoad(body);
}

function mlFuTemplateEditor() {
  const box = h('div', {});
  const sel = h('select', { class: 'inp', style: 'max-width:200px' });
  const hint = mlHint(); const st = mlHint();
  const text = h('textarea', { class: 'inp', spellcheck: 'false', style: 'width:100%;max-width:820px;height:340px;font:var(--fs-sm)/1.55 var(--font-mono)' });
  const prev = h('div', {});
  const load = async name => {
    const r = await api(`${MAIL_API}/followup/templates?name=${encodeURIComponent(name || 'de')}`).catch(fail); if (!r) return;
    sel.innerHTML = ''; for (const n of r.names) sel.append(h('option', { value: n, selected: n === r.name }, n));
    text.value = r.text; hint.textContent = r.prev_text ? mt('c.tpl_prev', { n: r.prev_text.length }) : '';
  };
  sel.onchange = () => load(sel.value);
  const save = h('button', { class: 'btn', onclick: async () => {
    const r = await api(`${MAIL_API}/followup/templates/${encodeURIComponent(sel.value)}`, { body: { text: text.value } }).catch(fail); if (!r) return;
    st.textContent = mt('c.tpl_saved', { name: r.name }); await load(r.name);
  } }, mt('f.tpl_save'));
  const pv = h('button', { class: 'btn', onclick: async () => {
    const r = await api(`${MAIL_API}/followup/preview?template=${encodeURIComponent(sel.value)}`).catch(fail); if (!r) return;
    prev.innerHTML = ''; prev.append(h('div', { style: 'max-width:820px;border-top:1px solid var(--line);padding:8px 0' }, h('div', {}, h('b', {}, r.subject)),
      h('pre', { style: 'white-space:pre-wrap;font:var(--fs-sm2)/1.55 var(--font-sans, inherit);margin:10px 0 0' }, r.text)));
  } }, mt('f.preview'));
  box.append(mlH(mt('f.tpl')), mlP(mt('f.tpl_hint')), mlRow(mlHint(mt('f.variant')), sel, hint), text, mlRow(save, pv, st), prev);
  load('de');
  return box;
}

/* ── Newsletter (both) ───────────────────────────────────────────────────────────────────────── */
/* Two sub pages under the Newsletter tab: Erstellen (the base: pick, brief + writer, text, preview, send, opt-outs)
   and Statistik (subscribers, campaigns, open rate). */
async function mlNewsletter(sc) {
  const d = await api(`${MAIL_API}/newsletter`).catch(fail); if (!d || !sc.isConnected) return;
  (ML.sub === 'stats' ? mlNlStats : mlNlWrite)(sc, d);
}

function mlNlStats(sc, d) {
  const subs = d.subscribers || {}; const rl = d.recipients || { count: 0, excluded: {} }; const ex = rl.excluded || {}; const last = d.last_send;
  sc.append(mlP(mt('n.stats_intro')), mlCards(
    mlStat('👥', mt('n.k_subs'), subs.subscribed || 0, subs.host && subs.source ? mt('n.source', { s: subs.source }) : ''),
    mlStat('✉', mt('n.k_list'), rl.count),
    mlStat('◔', mt('n.k_rate'), `${d.open_rate_pct || 0} %`, `${d.opened_total || 0} / ${d.sent_total || 0}`),
    mlStat('▤', mt('n.k_campaigns'), d.history_count || 0),
    mlStat('🕒', mt('n.k_last'), last ? mlWhen(last.sent_at).slice(0, 10) : '—', last ? last.subject : '')));
  const list = h('div', {});
  if (!subs.configured) list.append(h('div', { class: 'empty-state' }, mt('n.none')));
  else {
    list.append(mlRow(...Object.entries(subs.counts || {}).map(([k, v]) => h('span', { class: 'chip' }, `${k} `, h('b', {}, String(v))))),
      mlRow(h('b', {}, mt('n.list', { n: rl.count })), mlHint(mt('n.excl', { opted: ex.opted_out || 0, blocked: ex.blocked || 0, dup: ex.duplicate || 0, inv: ex.invalid || 0 }))));
    if ((subs.samples || []).length) list.append(h('details', { style: 'margin:4px 0 10px' }, h('summary', { style: 'cursor:pointer' }, mt('n.samples')),
      h('ul', { style: 'margin:6px 0' }, subs.samples.map(x => h('li', {}, x.name ? `${x.name} <${x.email}>` : x.email)))));
  }
  const camp = (d.recent || []).length ? mlTable([mt('n.h_when'), mt('n.h_subject'), mt('n.h_state'), mt('n.h_sent'), mt('n.h_failed'), mt('n.h_opens')],
    d.recent.map(k => h('tr', {}, mlTd(mlWhen(k.sent_at)), mlTd(k.subject, k.note ? h('div', { class: 'mail-hint' }, k.note) : null),
      mlTd(mlState(k)), mlTd(`${k.sent} / ${k.recipients}`), mlTd(String(k.failed + k.unknown)), mlTd(String(k.opens))))) : mlHint(mt('n.history', { n: 0 }));
  const cs = mlSec(mt('n.open_rate'), h('p', {}, h('b', {}, mt('n.rate', { pct: d.open_rate_pct || 0, opened: d.opened_total || 0, sent: d.sent_total || 0 }))), camp);
  cs.classList.add('wide');
  sc.append(mlSec(`${mt('n.subs')}: ${subs.subscribed || 0}`, list), cs);
}

/* The writer run (one per app, status file on the server): polled every 2 s while it runs — on every page, so the
   header's busy gears and the finish notification follow it; the Erstellen page paints from ML.wr (ML.wPaint). */
const mlAgent = k => (k && MAIL_T.en[`a.${k}`] ? mt(`a.${k}`) : k || '?');
const mlSecs = s => (s == null ? '' : s < 120 ? mt('w.secs', { n: s }) : mt('w.mins', { n: Math.round(s / 60) }));
/** Seconds the agent's last finished run took (this browser): paces the writer's progress bar; 120 s before one. */
const mlExpect = k => +(JSON.parse(localStorage.getItem('zw-mail-nl-secs') || '{}')[k]) || 120;
const mlNlHref = '#mail&tab=newsletter';
async function mlWriterWatch() {
  clearTimeout(ML.wTimer); ML.wTimer = null;
  const w = await fetch(`${MAIL_API}/newsletter/writer`).then(x => (x.ok ? x.json() : null)).catch(() => null);
  if (w) {
    // right after Start the server may still show the previous run: wait (≤ 15 s) for the new one
    const nw = ML.wNew, stale = nw && w.state !== 'running' && (w.started_epoch ?? null) === nw.prev && Date.now() < nw.until;
    if (!stale) {
      if (nw) { ML.wNew = null; ML.wMine = w.started_epoch ?? null; }
      const was = ML.wr?.state; ML.wr = w;
      if (w.state === 'running') zw.busy('mail:writer', mt('w.busy', { agent: mlAgent(w.agent) }), { since: w.started_epoch ? new Date(w.started_epoch * 1000).toISOString() : undefined, open: () => openIn(mlNlHref, 'here') });
      else { zw.idle('mail:writer'); ML.wStopping = false; if (was === 'running') mlWriterDone(w); }
      ML.wPaint?.();
    }
  }
  if (ML.wNew || ML.wr?.state === 'running') ML.wTimer = setTimeout(mlWriterWatch, 2000);
}
function mlWriterDone(w) {
  const agent = mlAgent(w.agent), open = () => openIn(mlNlHref, 'here');
  if (w.state === 'done') {
    if (w.seconds > 0) localStorage.setItem('zw-mail-nl-secs', JSON.stringify({ ...JSON.parse(localStorage.getItem('zw-mail-nl-secs') || '{}'), [w.agent]: w.seconds }));
    toast(mt('w.notify_ok')); sysNotify(mt('w.notify_ok'), mt('w.done', { chars: w.chars || 0, agent, secs: mlSecs(w.seconds) }), open);
  }
  else if (w.state === 'error') { toast(mt('w.error', { agent, error: w.error || '?' }), 'err'); sysNotify(mt('w.notify_err'), w.error || '', open); }
}

/** The send watch (one per app): polls /newsletter/status every 2 s while a campaign runs or waits; paints the send
 *  section (ML.sPaint) and the header gears (s.busy / s.busy_wait with {done,total,paused}); notifies once when the
 *  campaign leaves running. */
async function mlSendWatch() {
  clearTimeout(ML.sTimer); ML.sTimer = null;
  const s = await fetch(`${MAIL_API}/newsletter/status`).then(x => (x.ok ? x.json() : null)).catch(() => null);
  if (!s) { if (ML.sTimer == null && ML.s?.campaign) ML.sTimer = setTimeout(mlSendWatch, 5000); return; }
  const was = ML.s?.campaign;
  ML.s = s;
  ML.sPaint?.();
  if (s.running) {
    const c = s.campaign || {};
    zw.busy('mail:nl', mt('s.busy'), { done: c.sent ?? 0, total: c.recipients ?? 0, paused: c.state === 'waiting', open: () => openIn(mlNlHref, 'here') });
    ML.sTimer = setTimeout(mlSendWatch, 2000); return;
  }
  if (s.campaign) {
    const c = s.campaign;
    if (c.state === 'waiting') zw.busy('mail:nl', mt('s.busy_wait', { at: mlWhen(c.resume_at) }), { done: c.sent ?? 0, total: c.recipients ?? 0, paused: true, open: () => openIn(mlNlHref, 'here') });
    else zw.idle('mail:nl');
    if (was && was.state === 'running' && c.state !== 'running') {
      if (c.state === 'done') { toast(mt('s.notify_done')); sysNotify(mt('s.notify_done'), mt('s.done', { sent: c.sent, total: c.recipients }), () => openIn(mlNlHref, 'here')); }
      else if (c.state === 'waiting') sysNotify(mt('s.notify_wait', { at: mlWhen(c.resume_at) }), mt('s.hint_wait', { at: mlWhen(c.resume_at) }), () => openIn(mlNlHref, 'here'));
    }
    if (c.state === 'waiting') ML.sTimer = setTimeout(mlSendWatch, 30000);
  } else zw.idle('mail:nl');
}

/** The picker of featured items (the host's FeaturedSource, e.g. products): the kernel's select-list (search on top, a
 *  row click adds / takes out) beside the pick as a 2-column grid of cards (picture + facts, ✕ takes one out). None
 *  is a valid pick. `initial` seeds the pick (the working draft's); `changed()` runs after a toggle and after `set`.
 *  Returns {el, ids(), set}. */
function mlPicker(feat, initial, changed) {
  let items = [...(initial || [])];
  const grid = h('div', { class: 'mail-feat' }), count = mlHint();
  const noImg = () => h('span', { class: 'mail-noimg' });
  const has = id => items.some(x => x.id === id);
  const toggle = it => {
    if (!has(it.id) && items.length >= feat.max) { toast(mt('n.p_full', { max: feat.max }), 'warn'); return; }
    items = has(it.id) ? items.filter(x => x.id !== it.id) : [...items, it];
    paint(); changed();
  };
  const list = zw.selectList({
    placeholder: mt('n.p_search'), isOn: has, pick: p => toggle(p.item),
    search: async q => ((await api(`${MAIL_API}/newsletter/featured/search?q=${encodeURIComponent(q)}`)).items || [])
      .map(it => ({ id: it.id, code: it.code, title: it.title, sub: [...(it.lines || []), it.price].filter(Boolean).join(' · '), image: it.image, item: it })),
  });
  const paint = () => {
    count.textContent = items.length ? mt('n.p_count', { n: items.length, max: feat.max }) : mt('n.p_none');
    grid.replaceChildren(...items.map(it => h('div', { class: 'scard' }, it.image ? coverImg({ src: thumb(it.image, 640), alt: '' }, noImg) : noImg(),
      h('div', { class: 'grow' }, h('div', { class: 'nm' }, it.title), it.code ? h('div', { class: 'mail-hint mono' }, it.code) : null, ...(it.lines || []).map(l => h('div', { class: 'mail-hint' }, l)), it.price ? h('div', { class: 'mail-hint' }, it.price) : null,
        it.url ? h('a', { class: 'mail-hint', href: it.url, onclick: e => { e.preventDefault(); e.stopPropagation(); openIn(it.url, 'window'); } }, mt('n.shop')) : null),
      h('button', { class: 'btn sm', title: mt('n.p_remove'), 'aria-label': mt('n.p_remove'), onclick: () => toggle(it) }, '✕'))));
    grid.hidden = !items.length;
    list.refresh();
  };
  paint();
  return { el: [mlP(mt('n.p_hint', { label: feat.label })), h('div', { class: 'mail-pickwrap' }, list.el, h('div', {}, count, grid))], ids: () => items.map(x => x.id), set: next => { items = [...(next || [])]; paint(); } };
}

function mlNlWrite(sc, d) {
  const subs = d.subscribers || {}; const rl = d.recipients || { count: 0 };
  const steps = h('div', { class: 'mail-steps' });
  sc.append(mlP(mt('n.intro')), steps);
  const pLine = mlHint();
  let W = d.working || null;   // the working copy: an `edit` draft row
  const pick = d.featured ? mlPicker(d.featured, W?.items || [], () => { pLine.textContent = pick.ids().length ? mt('n.products_line') : ''; queueSave(); }) : null;
  const featured = () => (pick ? pick.ids() : []);

  // subject + text (built first: the writer's draft lands here)
  const ids = d.identities || [];
  const ident = h('select', { class: 'inp', style: 'max-width:180px' }, ids.map(k => h('option', { value: k }, k)));
  const subject = h('input', { class: 'inp', placeholder: mt('n.subject'), style: 'width:100%;margin-bottom:6px', value: W?.subject || '' });
  const text = h('textarea', { class: 'inp', spellcheck: 'true', style: 'width:100%;height:320px;font:var(--fs-sm2)/1.55 var(--font-sans, inherit)' });
  const chars = mlHint();
  const upd = () => { chars.textContent = mt('n.chars', { n: text.value.length }); };
  text.value = W?.text || ''; upd();
  const chipRow = h('div', { class: 'mail-row' }), subjLen = mlHint(), saveHint = mlHint();
  const subjectHint = () => {
    const n = subject.value.trim().length;
    subjLen.textContent = n ? mt(n > 60 ? 'n.subject_long' : 'n.subject_len', { n }) : '';
    const cands = W?.subjects || [];
    chipRow.hidden = !cands.length;
    chipRow.replaceChildren(mlHint(mt('n.subjects')), ...cands.map(s => h('button', { class: 'chip', 'aria-pressed': String(s === subject.value.trim()), onclick: () => { subject.value = s; subjectHint(); queueSave(); } }, s)));
  };
  let saveT = null, saving = null;
  const queueSave = () => { clearTimeout(saveT); saveT = setTimeout(flush, 1000); };
  const flush = async () => {
    clearTimeout(saveT); saveT = null;
    if (saving) await saving;
    const body = { subject: subject.value, text: text.value, featured: featured() };
    if (W && body.subject.trim() === W.subject && body.text === W.text && JSON.stringify(body.featured) === JSON.stringify(W.featured)) return;
    saveHint.textContent = mt('d.saving');
    saving = api(W ? `${MAIL_API}/newsletter/drafts/${W.id}` : `${MAIL_API}/newsletter/drafts`, { body })
      .then(r => { const forked = !W || r.draft.id !== W.id; W = r.draft; saveHint.textContent = mt('d.saved', { id: W.id, time: mlWhen(W.updated_at).slice(11) }); if (forked) reloadDrafts(); })
      .catch(e => { saveHint.textContent = mt('d.save_err', { e: e?.message || String(e) }); })
      .finally(() => { saving = null; });
    await saving;
  };
  subject.oninput = () => { subjectHint(); queueSave(); };
  text.oninput = () => { upd(); queueSave(); };
  const onHide = () => { if (!text.isConnected) document.removeEventListener('visibilitychange', onHide); else if (document.visibilityState === 'hidden') flush(); };
  document.addEventListener('visibilitychange', onHide);
  const draft = () => ({ subject: subject.value.trim(), text: text.value, identity: ident.value || undefined, featured: featured() });

  // brief + writer: one button per agent; while it runs they give way to Stop (dev-guide: Start becomes Stop)
  const brief = h('textarea', { class: 'inp mail-brief', placeholder: mt('n.brief_ph'), spellcheck: 'true', 'aria-label': mt('n.brief') });
  brief.value = localStorage.getItem('zw-mail-nl-brief') || '';
  brief.oninput = () => localStorage.setItem('zw-mail-nl-brief', brief.value);
  const agentRow = h('div', { class: 'mail-row' }), applyRow = h('div', { class: 'mail-row' });
  const prog = zw.progress({ label: mt('n.brief') });
  const start = async key => {
    if (!brief.value.trim()) { toast(mt('n.brief_empty'), 'warn'); brief.focus(); return; }
    notifyAsk();
    await flush();
    const prev = ML.wr?.started_epoch ?? null;
    const r = await api(`${MAIL_API}/newsletter/generate`, { body: { brief: brief.value, agent: key, featured: featured() } }).catch(fail); if (!r) return;
    ML.wNew = { prev, until: Date.now() + 15000 }; ML.wMine = null;
    ML.wr = { state: 'running', agent: key, started_epoch: Math.floor(Date.now() / 1000) };   // painted at once; the poll brings the server's
    ML.wPaint?.(); mlWriterWatch();
  };
  const apply = async w => {
    if (w.draft_id) await applyDraft(w.draft_id);
    else {
      await flush();
      const r = await api(`${MAIL_API}/newsletter/drafts`, { body: { subject: w.subject || '', subjects: w.subjects || [], text: w.text || '', featured: featured() } }).catch(fail); if (!r) return;
      W = r.draft; subject.value = W.subject; text.value = W.text; upd(); subjectHint(); reloadDrafts();
    }
    paint();
  };
  let seenDraft = null;
  // what a send needs: the missing field is named and focused
  const ready = () => {
    const miss = !subject.value.trim() ? [subject, 'n.no_subject'] : !text.value.trim() ? [text, 'n.no_text'] : null;
    if (miss) { toast(mt(miss[1]), 'warn'); miss[0].focus(); }
    return !miss;
  };
  let painted = null;
  const paint = () => {
    if (!agentRow.isConnected) { if (ML.wPaint === paint) ML.wPaint = null; return; }
    const w = ML.wr || { state: 'idle' }, agent = mlAgent(w.agent), running = w.state === 'running';
    if (painted !== (running ? 'running' : 'idle')) {
      painted = running ? 'running' : 'idle';
      if (running) {
        const stop = h('button', { class: 'btn danger', disabled: !!ML.wStopping, onclick: async () => {
          ML.wStopping = true; stop.disabled = true; stop.textContent = mt('w.stopping');
          await api(`${MAIL_API}/newsletter/writer/stop`, { body: {} }).catch(fail); mlWriterWatch();
        } }, mt(ML.wStopping ? 'w.stopping' : 'w.stop'));
        agentRow.replaceChildren(mlHint(mt('n.agents')), stop);
      } else agentRow.replaceChildren(mlHint(mt('n.agents')), ...(d.agents || []).map(k => h('button', { class: 'btn', title: mt(`a.${k}_t`), disabled: !d.writer_configured, onclick: () => start(k) }, mlAgent(k))),
        ...(d.writer_configured ? [] : [mlHint(mt('n.no_writer'))]));
    }
    applyRow.replaceChildren();
    const since = w.started_epoch ? new Date(w.started_epoch * 1000).toISOString() : null;
    if (running) prog.set({ running: true, since, expect: mlExpect(w.agent), detail: mt('w.running', { agent }), hint: mt('w.hint') });
    else if (w.state === 'done') {
      if (w.draft_id && w.draft_id !== seenDraft) { seenDraft = w.draft_id; reloadDrafts(); }
      const done = (W && w.draft_id && W.parent_id === w.draft_id) || text.value.trim() === (w.text || '').trim();
      // a run started in this window lands in the editor by itself; any other waits for a click
      if (!done && ML.wMine != null && ML.wMine === w.started_epoch) { ML.wMine = null; apply(w); return; }
      prog.set({ tone: 'ok', detail: mt('w.done', { chars: w.chars || 0, agent, secs: mlSecs(w.seconds) }) + (done ? ` — ${mt('w.applied')}` : '') + (w.draft_error ? ` — ${w.draft_error}` : '') });
      if (!done) applyRow.append(h('button', { class: 'btn primary', onclick: () => apply(w) }, mt('w.apply')));
    } else if (w.state === 'error') prog.set({ tone: 'bad', detail: mt('w.error', { agent, error: w.error || '?' }) });
    else if (w.state === 'stopped') prog.set({ tone: 'warn', detail: mt('w.stopped') });
    else prog.set(null);
  };

  // Entwürfe: the draft history (the working copy is the `edit` row; a writer run adds a `writer` row)
  const dList = h('div', { class: 'mail-drafts' }), dMore = h('button', { class: 'btn sm', hidden: true });
  let dShown = 0;
  const tile = x => h('div', { class: `mail-draft${W && x.id === W.id ? ' working' : ''}${x.deleted_at ? ' trash' : ''}`, role: 'button', tabindex: '0', title: x.subject || x.text.slice(0, 80),
    onclick: async () => { if (!x.deleted_at) await applyDraft(x.id); },
    onkeydown: async e => { if ((e.key === 'Enter' || e.key === ' ') && !x.deleted_at) { e.preventDefault(); await applyDraft(x.id); } } },
    h('div', { class: 'grow' }, h('div', { class: 'nm' }, x.subject || x.text.slice(0, 80) || '—'),
      h('div', { class: 'mail-hint' }, `${mlWhen(x.updated_at)} · ${x.source === 'writer' ? mlAgent(x.agent) : mt('d.edit')}${x.source === 'import' ? ` · ${mt('d.import')}` : ''}${x.deleted_at ? ` · ✕ ${mt('d.delete')}` : ''}`)),
    x.parent_id ? h('span', { class: 'mail-hint' }, `↳ #${x.parent_id}`) : null,
    x.items?.length ? h('span', { class: 'mail-hint' }, mt(x.items.length === 1 ? 'd.product' : 'd.products', { n: x.items.length })) : null,
    W && x.id === W.id ? h('span', { class: 'mail-hint' }, `● ${mt('d.working')}`) : null,
    x.deleted_at ? h('button', { class: 'btn sm', onclick: async e => { e.stopPropagation(); await api(`${MAIL_API}/newsletter/drafts/${x.id}/restore`, { body: {} }).catch(fail); reloadDrafts(); } }, mt('d.restore'))
      : h('button', { class: 'btn sm danger', title: mt('d.delete'), 'aria-label': mt('d.delete'), onclick: async e => { e.stopPropagation(); await delDraft(x); } }, '✕'),
    x.source === 'writer' ? h('button', { class: 'btn sm primary', title: mt('w.apply'), onclick: async e => { e.stopPropagation(); await applyDraft(x.id); } }, mt('w.apply')) : null);
  const reloadDrafts = async () => {
    const r = await api(`${MAIL_API}/newsletter/drafts?limit=30`).catch(fail); if (!r || !dList.isConnected) return;
    dShown = (r.drafts || []).length;
    dList.replaceChildren(...(r.drafts || []).map(tile));
    dMore.hidden = dShown < (r.total || 0);
  };
  dMore.onclick = async () => {
    const r = await api(`${MAIL_API}/newsletter/drafts?limit=30&offset=${dShown}`).catch(fail); if (!r) return;
    dShown += (r.drafts || []).length; dList.append(...(r.drafts || []).map(tile)); dMore.hidden = dShown >= (r.total || 0);
  };
  const applyDraft = async id => {
    await flush();
    const r = await api(`${MAIL_API}/newsletter/drafts`, { body: { from: id } }).catch(fail); if (!r) return;
    W = r.draft; subject.value = W.subject; text.value = W.text; upd(); subjectHint();
    if (pick) pick.set(W.items || []);
    pLine.textContent = pick && pick.ids().length ? mt('n.products_line') : '';
    queueSave(); toast(mt('d.applied', { id: W.id }));
    if (W.items?.length) toast(mt('d.picked', { n: W.items.length }));
    reloadDrafts();
  };
  const delDraft = async x => {
    const label = mt('d.deleted', { id: x.id });
    pushUndo(async () => { await api(`${MAIL_API}/newsletter/drafts/${x.id}/restore`, { body: {} }); reloadDrafts(); }, label);
    await api(`${MAIL_API}/newsletter/drafts/${x.id}`, { method: 'DELETE' }).catch(fail);
    toast(label); reloadDrafts();
  };

  // preview
  const frame = h('div', { style: 'max-width:680px;border:1px solid var(--line);border-radius:var(--radius);padding:4px;background:#fff;color:#111' });
  frame.hidden = true;
  const pv = h('button', { class: 'btn', onclick: async () => {
    await flush();
    const r = await api(`${MAIL_API}/newsletter/preview`, { body: draft() }).catch(fail); if (!r) return;
    const f = h('iframe', { sandbox: '', style: 'width:100%;height:760px;border:0' }); f.srcdoc = r.html; frame.innerHTML = '';
    frame.append(h('div', { style: 'padding:6px 10px;font-size:13px;border-bottom:1px solid #ddd' }, h('b', {}, r.subject), ` · ${r.from}`));
    frame.append(f); frame.hidden = false;
  } }, mt('f.preview'));

  // test + send
  const off = !ML.cfg.send_enabled;
  const testTo = h('input', { class: 'inp', type: 'email', placeholder: 'test@example.com', style: 'max-width:230px', value: ML.cfg.test_to || '' });
  const test = h('button', { class: 'btn', disabled: off, onclick: async () => {
    const to = testTo.value.trim(); if (!mlValid(to)) { toast(mt('c.bad_to'), 'warn'); return; }
    if (!ready()) return;
    await flush();
    const r = await api(`${MAIL_API}/newsletter/test`, { body: { ...draft(), to } }).catch(fail); if (!r) return;
    if (r.ok) toast(mt('n.test_ok', { to })); else toast(r.error || 'error', 'err');
  } }, mt('n.test'));
  const prog2 = zw.progress({ label: mt('n.send') });
  const actRow = h('div', { class: 'mail-row' }), dailyHint = mlHint();
  const sendBtn = h('button', { class: 'btn primary', disabled: off || !rl.count }, mt('n.send_btn'));
  const resume = h('button', { class: 'btn', hidden: true });
  const paintSend = () => {
    if (!sendBtn.isConnected) return;
    const s = ML.s, c = s?.campaign, running = !!s?.running, waiting = !!c && c.state === 'waiting';
    prog2.set(running ? { running: true, done: c.sent ?? 0, total: c.recipients ?? 0, detail: mt('s.detail', { sent: c.sent ?? 0, failed: c.failed ?? 0, skipped: c.skipped ?? 0 }), hint: mt('s.hint_run') }
      : waiting ? { done: c.sent ?? 0, total: c.recipients ?? 0, detail: mt('st.waiting', { at: mlWhen(c.resume_at) }), hint: mt('s.hint_wait', { at: mlWhen(c.resume_at) }) } : null);
    const today = s?.daily;
    dailyHint.textContent = today ? mt('s.daily', { n: today.today, limit: today.limit, at: mlWhen(today.next_reset) }) : '';
    actRow.replaceChildren();
    if (running) actRow.append(h('button', { class: 'btn danger', onclick: async () => { await api(`${MAIL_API}/newsletter/stop`, { body: {} }).catch(fail); mlSendWatch(); } }, mt('n.stop')));
    if (waiting) {
      resume.hidden = false; resume.textContent = mt('s.resume_now');
      resume.onclick = async () => { await api(`${MAIL_API}/newsletter/resume`, { body: { campaign: c.id } }).catch(fail); mlSendWatch(); };
      const n = Math.max(0, (c.recipients ?? 0) - (c.sent ?? 0));
      actRow.append(resume, h('button', { class: 'btn danger', onclick: async () => {
        if (!(await ask(mt('s.cancel_q', { n }), mt('s.cancel_ok'), false))) return;
        await api(`${MAIL_API}/newsletter/cancel`, { body: { campaign: c.id } }).catch(fail); mlSendWatch();
      } }, mt('s.cancel')));
    } else resume.hidden = true;
    sendBtn.textContent = mt('n.send_btn'); sendBtn.classList.add('primary'); sendBtn.classList.remove('danger'); sendBtn.disabled = off || !rl.count || running || waiting;
  };
  sendBtn.onclick = async () => {
    if (!ready()) return;
    await flush();
    const ck = await api(`${MAIL_API}/newsletter/check`, { body: draft() }).catch(fail); if (!ck) return;
    if (!ck.to_send) { toast(mt('n.nothing'), 'warn'); return; }
    const msg = mt('n.confirm', { subject: ck.subject, from: ck.from, n: ck.recipients, skip: ck.already_sent, todo: ck.to_send, first: (ck.first || []).join(', ') })
      + (ck.links?.length ? '\n\n' + ck.links.map(l => l.dropped ? `✕ ${l.url} — ${l.error}` : l.unchecked ? `? ${l.url} — ${l.error}` : `✓ ${l.url}`).join('\n') : '')
      + (ck.split ? '\n\n' + mt('s.split', { today: ck.split.today }) : '');
    if (!(await ask(msg, mt('n.confirm_ok'), false))) return;
    const r = await api(`${MAIL_API}/newsletter/send`, { body: { ...draft(), digest: ck.digest } }).catch(fail); if (!r) return;
    mlSendWatch();
  };

  // opt-outs: the list repaints in place (the draft above stays as typed)
  const unEmail = h('input', { class: 'inp', type: 'email', placeholder: 'name@example.com', style: 'max-width:260px' });
  const unList = h('div', {});
  const paintUnsubs = list => unList.replaceChildren((list || []).length ? h('ul', { style: 'margin:6px 0' }, list.map(u => h('li', {}, `${u.email} `, mlHint(String(u.created_at || '').slice(0, 10)), ' ',
    h('button', { class: 'btn sm', onclick: () => unsub(u.email, true) }, mt('n.unsub_rm'))))) : mlHint(mt('n.unsub_none')));
  const reloadUnsubs = async () => { const x = await api(`${MAIL_API}/newsletter`).catch(fail); if (x && unList.isConnected) paintUnsubs(x.unsubs); };
  const unsub = async (email, remove) => {
    const r = await api(`${MAIL_API}/newsletter/unsub`, { body: { email, remove } }).catch(fail); if (!r) return;
    const label = mt(remove ? 'n.unsub_undo_rm' : 'n.unsub_undo_on', { e: r.email });
    if (r.batch) pushUndo(r.batch, label);
    else if (!r.host && r.changed) pushUndo(async () => {
      await api(`${MAIL_API}/newsletter/unsub`, { body: { email: r.email, remove: !remove } });
      if (unList.isConnected) reloadUnsubs();
    }, label);
    else if (r.host) toast(mt('n.unsub_done_host', { e: r.email }));
    if (!remove) unEmail.value = '';
    reloadUnsubs();
  };
  paintUnsubs(d.unsubs);

  steps.append(
    pick ? (s => { s.classList.add('wide'); return s; })(mlSec(mt('n.products', { label: d.featured.label }), ...pick.el)) : null,
    mlSec(mt('n.brief'), brief, agentRow, prog.el, applyRow),
    mlSec(mt('n.editor'), subject, chipRow, mlRow(subjLen), text, mlRow(chars, saveHint), pLine),
    (s => { s.classList.add('wide'); return s; })(mlSec(mt('d.title'), mlP(mt('d.hint')), dList, dMore)),
    mlSec(mt('n.preview'), mlRow(pv), frame),
    mlSec(mt('n.send'), off ? h('p', { style: 'color:var(--warn);margin:8px 0' }, mt('c.send_off', { env: ML.cfg.send_env })) : null,
      mlRow(ids.length > 1 ? ident : null, testTo, test), mlRow(sendBtn, mlHint(`→ ${rl.count}`)), prog2.el, actRow, mlRow(dailyHint)),
    mlSec(mt('n.unsub'), mlP(mt('n.unsub_hint')), subs.host ? mlP(mt('n.unsub_host')) : null,
      mlRow(unEmail, h('button', { class: 'btn', onclick: () => { if (mlValid(unEmail.value)) unsub(unEmail.value.trim(), false); else toast(mt('c.bad_to'), 'warn'); } }, mt('n.unsub_add'))), unList));
  // the writer paints once its section is in the page (paint() drops itself when its row is gone)
  ML.wPaint = paint;
  ML.wr = d.writer || ML.wr;
  paint();
  if (ML.wr?.state === 'running' && !ML.wTimer) mlWriterWatch();
  ML.sPaint = paintSend; paintSend(); mlSendWatch(); reloadDrafts(); subjectHint();
}
