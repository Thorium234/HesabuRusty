# Kikai FinTech

Offline-first school-fee accounting for Kenyan secondary schools. The desktop client is written in Rust 2021 with Slint, stores money as integer cents, and uses an encrypted SQLite database.

## Run

Install Rust and the native C build tools required by SQLCipher/OpenSSL. On Windows, use the MSVC
toolchain as described below. On other platforms, run:

```powershell
cargo run
```

On Windows, the MinGW/GNU toolchain requires a working `ld`; if it reports
`x86_64-w64-mingw32-gcc: fatal error: cannot execute 'ld'`, the MinGW linker is missing or not configured.
Install Visual Studio Build Tools with the **Desktop development with C++** workload and a Windows SDK,
and install [Strawberry Perl](https://strawberryperl.com/). To run the app directly with Cargo, use the
**x64 Native Tools Command Prompt**:

```bat
rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal
cargo +stable-x86_64-pc-windows-msvc run
```

The build scripts locate Visual Studio and initialize its x64 compiler environment automatically, so
you can run them from a regular PowerShell or Command Prompt. To build a release executable, run:

```bat
build_windows.bat
```

The script installs the stable `x86_64-pc-windows-msvc` Rust toolchain and creates
`target\release\kikaifintech.exe`. To create a Windows installer, also install Inno Setup 6 and run
`build_installer.bat`; it uses the version in `Cargo.toml` by default. You can pass an explicit version
as its first argument. The installer offers Start Menu and optional desktop shortcuts. Uninstalling the
app does not remove its database or other data in `%LOCALAPPDATA%\KikaiFinTech`.

To publish a Windows installer release, push a `vMAJOR.MINOR.PATCH` tag (for example, `v1.0.1`):

```powershell
git tag v1.0.1
git push origin v1.0.1
```

GitHub Actions builds the installer using the tag's version and attaches it to a GitHub Release. See
[RELEASE.md](RELEASE.md) for the full local build and release steps.

The application creates its database under `%LOCALAPPDATA%\KikaiFinTech\kikaifintech.db` by default, separate from the legacy Java application's data. Set `KIKAI_DATABASE_PATH` to use a different file. The database is encrypted with SQLCipher; its random key is stored in the operating system credential store.

## First use

On first launch, create the initial Principal and Bursar accounts. Passwords must meet the application's 12-character minimum and are stored as Argon2id hashes. The Principal can add Bursar or Accounts Clerk accounts, configure the school's current academic year and term, and manage integration credentials.

Seed the included 2026 fee schedule, verify the school's profile and current term, then use **Bill current term for all active students** to post term charges. School-wide billing is atomic and repeat billing does not duplicate charges. The included day-scholar schedule covers term 1; boarding charges are seeded for all three terms.

## Finance operations

- Receipts use unique payment references and sequential receipt numbers. The ledger posts in integer cents and verifies debit/credit equality before commit.
- Payments apply first to arrears, then equally across outstanding voteheads for the current term, then equally to future terms. Remaining overpayment is retained as student credit and applied when new charges are billed.
- Only the Principal may post a cash exception or reverse a receipt. Voucher requests require a separate Principal approval before payment.
- CSV/XLSX student import validates the complete batch before commit. Balance exports are available in CSV and XLSX.
- Bank reconciliation imports text-extractable PDFs using a named-group regular expression. Automatic matching requires an exact amount and a unique reference match. Scanned PDFs require OCR before import; ambiguous entries stay in manual review.

## SMS and payment integrations

Configure SMS credentials in **Settings**. Africa's Talking uses its fixed HTTPS API endpoint; custom REST providers require an HTTPS URL. API keys and payment secrets are encrypted before storage using a key held by the operating system credential store. Review the recipient count and message preview before explicitly dispatching fee reminders. Provider delivery status is recorded in the SMS outbox.

M-Pesa callback handlers require an HMAC-SHA256 signature and payment references are idempotent. The callback listener and cloud poller are library services; they are not automatically exposed on startup. A production deployment must provide a secured HTTPS ingress, configure the callback route and signing secret, and test against provider sandbox credentials before enabling live payments. SMS and payment-provider behavior has not been validated against live accounts.

## Security and recovery

- SQLCipher encrypts the database; Argon2id protects account passwords; AES-256-GCM protects integration secrets.
- Role checks are enforced in service methods. Audit rows are append-only and protected from update/delete by database triggers.
- API endpoints must use HTTPS. Redirects are disabled for outbound provider requests; custom endpoints reject local IPs and common metadata/local hostnames.
- Keep Windows Credential Manager and the encrypted database together. Losing the database key makes the database unreadable. Back up the database and credential-store recovery material through an organization-approved protected process, and test restoring them before relying on backups.
- Do not place API keys in source files or distribute a populated database. Use a dedicated Windows account and restrict access to the application data directory.

## Tests

Run the test suite with:

```powershell
cargo test
```

Tests that open the default database should use a disposable profile and a temporary `KIKAI_DATABASE_PATH`; never run destructive database tests against a production school database.
