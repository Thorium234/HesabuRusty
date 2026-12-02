# Product

<!-- impeccable:product-schema 1 -->

## Platform

Desktop (cross-platform Slint; OS-specific support remains to be verified)

## Users

Principals, bursars, and accounts clerks at Kenyan secondary schools. Principals approve cash exceptions and vouchers; bursars manage school finances; accounts clerks may be given narrower access.

## Product Purpose

An offline-first school financial management application for student fees, receipting, accounting, bank reconciliation, reporting, and parent payment reminders. Success means accurate, traceable financial operations that remain usable without internet access.

## Positioning

School finance workflows designed around Kenyan secondary-school fee structures, bank pay-in slips, M-Pesa references, and a principal-approved cash exception policy.

## Operating Context

The application is used by school finance staff on a desktop. It must support offline operation, KSh accounting, the 2026 boarding/day fee structure in the legacy project, imports and exports, and optional online payment and messaging integrations.

## Capabilities and Constraints

- The supplied specification requires a Rust 2021/2024 and Slint rewrite of the JavaFX application.
- Money must use exact fixed-point or decimal representations, and posting must be transactional.
- The database is specified to use SQLCipher; credentials must be protected at rest.
- Required workflows include authentication and role checks, students, fee structures, receipts and allocations, vouchers, reconciliation, SMS, reports, audit logging, and optional payment callbacks/sync.
- The source project documents a 2026 boarding total of KSh 40,500 and day-scholar lunch of KSh 5,500. These values must be checked against source data during the port.
- The supplied directive ends at the documentation-phase heading; detailed documentation deliverables beyond the preceding requirements are unspecified.
- **Assumptions from the no-questions instruction:** the desktop application should target Windows first while keeping Slint-compatible cross-platform structure; Africa's Talking and M-Pesa are opt-in integrations; no real API credentials or sample parent contact data are available and none should be invented.

## Brand Commitments

The supplied directive names the product Kikai FinTech and requires a modern, high-trust institutional fintech interface, not a legacy JavaFX look. It pins off-white/slate surfaces, deep emerald/navy accents, subtle borders, accessible semantic status badges, tabular KSh figures, and keyboard-friendly bursar receipting.

## Evidence on Hand

- Legacy source: `../kikaifinTech-main/`
- Legacy feature and fee documentation: `../kikaifinTech-main/README.md`
- Rewrite requirements: the user-provided 102-line directive (its final section is only a documentation heading).
- No verified external provider credentials, payment endpoint, or user contact dataset was supplied.

## Product Principles

1. Financial entries are exact, atomic, and attributable.
2. Core school workflows remain available offline.
3. Authorization is enforced by services, not merely hidden UI controls.
4. Imported and externally supplied data is validated and reviewable.
5. Integrations are optional, explicit, and never fabricate successful delivery.
