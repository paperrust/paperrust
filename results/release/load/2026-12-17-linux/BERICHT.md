# Last- und Dauertest 17./18.12.2026 (Stand nach sqlx 0.9)

Suite `tests/stress` gegen einen Release-Build des aktuellen Stands (Commit `0bd0527f` + Korrektur
unten), Betrieb im veröffentlichten Image 0.1.3 mit ausgetauschtem Programm (gleiche Laufzeitteile:
PDFium, Tesseract, OCR-Modelle). Ziel: prüfen, ob die Umstellung auf sqlx 0.9 / SQLite 3.54 und die
übrigen Abhängigkeits-Updates unter Last Fehler bringen.

## Bedingungen

- Linux-Server (AMD EPYC Genoa, 16 vCPU, 62 GB RAM, geteilt mit anderen Diensten – Rauschen möglich).
- PaperRust-Container begrenzt auf 6 CPU und 8 GB, PostgreSQL 17.12 (eigener Container, 4 GB).
- Leere Datenbank + Stammdaten (20 Tags, 12 Korrespondenten, 8 Dokumenttypen, 2 Benutzer), Anmeldung per Token.
- Lasterzeuger auf demselben Rechner (Python, Standardbibliothek).

## Ergebnis

| Lauf | Inhalt | Anfragen | Serverfehler (5xx/Abbruch) | Befunde |
|---|---|---|---|---|
| 1 | s1 s4 s3 s5 s2 s8 | 18 215 | 0 | 0 ¹ |
| 1 | s6 Dauerlauf 3 h, 10 Nutzer | 206 726 | 0 | 0 |
| 2 (mit Korrektur) | s1 s4 s3 s5 s2 s8, je zweimal | 43 980 | 0 | 0 |

- s2 (20 Nutzer gemischt, 5 min): Median 6,5 ms, 95 % 74,5 ms, 99 % 139 ms (Lauf 1);
  Lauf 2: 7,6 / 75 / 149 ms.
- s6 3 h: Median 7,4 ms, 95 % 97 ms, 99 % 274 ms. Ausreißer bis 14,4 s gehäuft in einer Minute
  (22:03 UTC): gleichzeitig meldete PostgreSQL `COMMIT` mit 3–4,7 s – Schreibstau des geteilten
  Speichers, wie im Dauerlauf vom 19.11.2026. Konsistenz am Ende: 2241 Dokumente, keine fehlenden
  Dateien, keine Waisen, Suchindex vollständig, Warteschlange leer.
- Speicher PaperRust (RSS) im Dauerlauf: 191 → 355 MB (Spitze 450 MB), Steigung zweite Hälfte
  0,44 MB/min (Grenze der Suite 2 MB/min). Die Zahl der Dokumente wuchs dabei von 338 auf 2241;
  Threads 13–27, offene Dateien 40–54, DB-Verbindungen 14–21, alle ohne Trend. Ein längerer Lauf
  (24 h) wie am 19.11. wurde wegen des geteilten Servers nicht gemacht.
- Erwartete 4xx/Fehlschläge: leere Datei/`.exe` (s4) und absichtlich kaputte/abgeschnittene PDFs.

¹ **Gefundener Fehler (behoben):** In Lauf 1 schlug am Ende von s8 eine Aufgaben-Nacharbeit
`bulk_update_documents` mit `deadlock detected` fehl. Der Tag-INSERT eines Workflows „Dokument
geändert“ (gebündelter Pfad, autocommit) wurde gegen ein gleichzeitiges `bulk_edit modify_tags` als
Opfer gewählt; es gab keinen neuen Versuch, die Aufgabe blieb `FAILURE`. Die Suite meldete das nicht,
weil sie nur Fehlschläge *ohne* Fehlertext zählte.
- Korrektur: `pl-consumer` `workflows::apply_simple_action` wiederholt die Tag-Änderungen
  (`add_nested_tags`, `remove_tags`, `clear_tags`) bei 40P01/40001 bis `MAX_ATTEMPTS` (der
  INSERT/DELETE ist dort der erste Schreibvorgang; ein abgebrochener schrieb nichts).
  Regressionstest `workflows::tests::tag_write_retries_deadlock_only`.
- Suite: jede fehlgeschlagene Aufgabe außer Einlesen und jeder Datenbankfehler ist jetzt ein Befund.
- Lauf 2 zeigt den Fall einmal wieder (`workflow tag change retried after … deadlock`), diesmal
  aufgefangen; keine fehlgeschlagene Aufgabe außer den absichtlich kaputten Dateien.

## Dateien

- `lauf1-standard.md`, `lauf1-dauerlauf-3h.md`, `lauf2-standard-2x.md`: Zusammenfassungen der Suite.
- Lauf 1 Standard: der erste Versuch ohne Stammdaten (viele 400 durch feste IDs der Suite) ist nicht
  aufgeführt; er zeigte ebenfalls 0 Serverfehler.
