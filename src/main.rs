use chrono::{Datelike, NaiveDate};
use kikaifintech::{
    accounting::{ReceiptService, VoucherService},
    auth::AuthenticationService,
    config::{AppSettings, SecretSettings},
    db::Database,
    imports::{
        commit_students, import_bank_pdf, import_students_csv, import_students_xlsx,
        reconcile_entry, BankPattern, ReconciliationMatch,
    },
    messaging::{preview as preview_sms, SmsGatewayConfig, SmsProvider, SmsRecipient, SmsService},
    models::{
        BoardingStatus, NewStudent, PaymentMethod, ReceiptRequest, Role, UserContext,
        VoucherRequest,
    },
    money::from_cents,
    reporting::{export_balances_csv, export_balances_xlsx, export_student_import_template},
    students::StudentService,
    AppError, AppResult,
};
use rust_decimal::Decimal;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, collections::BTreeMap, path::PathBuf, rc::Rc, str::FromStr, sync::Arc};

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let database = Arc::new(Database::open_default()?);
    database.seed_2026_fee_structure()?;
    let initialized = AuthenticationService::new(&database).is_initialized()?;
    let window = MainWindow::new()?;
    let settings = AppSettings::load(&database)?;
    window.set_setup_required(!initialized);
    window.set_school_name(settings.school.name.into());
    window.set_bank_regex(settings.bank_regex.unwrap_or_default().into());
    window.set_payment_sms_enabled(settings.confirmation_sms_enabled);
    window.set_school_address(settings.school.postal_address.into());
    window.set_bank_name(settings.school.bank_name.into());
    window.set_bank_account(settings.school.bank_account.into());
    window.set_paybill(settings.school.paybill.into());
    window.set_academic_year(settings.school.academic_year.to_string().into());
    window.set_current_term(settings.school.term.to_string().into());
    let session: Rc<RefCell<Option<UserContext>>> = Rc::new(RefCell::new(None));

    wire_callbacks(&window, database, session)?;
    window.run()?;
    Ok(())
}

fn wire_callbacks(
    window: &MainWindow,
    database: Arc<Database>,
    session: Rc<RefCell<Option<UserContext>>>,
) -> AppResult<()> {
    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_charge_current_term(move || {
            let result = (|| -> AppResult<usize> {
                let actor = current_user(&session)?;
                let school = AppSettings::load(&db)?.school;
                ReceiptService::new(&db).charge_all_current_term(
                    &actor,
                    school.academic_year,
                    school.term,
                )
            })();
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(count) => {
                        window.set_status_message(
                            format!(
                                "Posted {count} fee charge(s) for the configured current term."
                            )
                            .into(),
                        );
                        if let Ok(actor) = current_user(&session) {
                            refresh(&window, &db, &actor);
                        }
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_setup_school(
            move |school, p_user, p_name, p_password, b_user, b_name, b_password| {
                let result = (|| -> AppResult<UserContext> {
                    let auth = AuthenticationService::new(&db);
                    auth.initialize_school(
                        &p_user.to_string(),
                        &p_name.to_string(),
                        &p_password.to_string(),
                        &b_user.to_string(),
                        &b_name.to_string(),
                        &b_password.to_string(),
                        &school.to_string(),
                    )?;
                    db.seed_2026_fee_structure()?;
                    auth.login(&p_user.to_string(), &p_password.to_string())
                })();
                if let Some(window) = weak.upgrade() {
                    match result {
                        Ok(user) => {
                            *session.borrow_mut() = Some(user.clone());
                            window.set_setup_required(false);
                            set_session(&window, &user);
                            window.set_authenticated(true);
                            window.set_status_message(
                                "School setup is complete. Your initial fee structure is ready."
                                    .into(),
                            );
                            refresh(&window, &db, &user);
                        }
                        Err(error) => window.set_status_message(error.to_string().into()),
                    }
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_import_students(move |path, format| {
            let result = (|| -> AppResult<usize> {
                let actor = current_user(&session)?;
                let path = PathBuf::from(path.to_string());
                let imported = match format.as_str() {
                    "csv" => import_students_csv(std::fs::File::open(&path)?)?,
                    "xlsx" => import_students_xlsx(&path)?,
                    _ => {
                        return Err(AppError::InvalidInput(
                            "student import supports CSV and XLSX only".into(),
                        ))
                    }
                };
                if !imported.issues.is_empty() {
                    let details = imported
                        .issues
                        .iter()
                        .take(10)
                        .map(|issue| {
                            format!("row {} {}: {}", issue.row, issue.field, issue.message)
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(AppError::InvalidInput(format!(
                        "{} validation issue(s); no rows imported. {}",
                        imported.issues.len(),
                        details
                    )));
                }
                commit_students(&db, &actor, &imported)
            })();
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(count) => {
                        window.set_student_import_path("".into());
                        window.set_status_message(format!("Imported {count} students.").into());
                        if let Ok(actor) = current_user(&session) {
                            refresh(&window, &db, &actor);
                        }
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_login(move |username, password| {
            let result =
                AuthenticationService::new(&db).login(&username.to_string(), &password.to_string());
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(user) => {
                        *session.borrow_mut() = Some(user.clone());
                        set_session(&window, &user);
                        window.set_authenticated(true);
                        window.set_login_password("".into());
                        window.set_status_message("Signed in.".into());
                        refresh(&window, &db, &user);
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_navigate(move |page| {
            if let Some(window) = weak.upgrade() {
                window.set_current_page(page);
                window.set_status_message("".into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let session = session.clone();
        window.on_logout(move || {
            *session.borrow_mut() = None;
            if let Some(window) = weak.upgrade() {
                window.set_authenticated(false);
                window.set_login_username("".into());
                window.set_login_password("".into());
                window.set_status_message("".into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_add_student(move |adm, name, form, stream, phone, boarding| {
            let result = (|| -> AppResult<()> {
                let actor = current_user(&session)?;
                let boarding = match boarding.trim().to_ascii_lowercase().as_str() {
                    "day" | "day scholar" => BoardingStatus::Day,
                    "boarding" | "" => BoardingStatus::Boarding,
                    _ => {
                        return Err(AppError::InvalidInput(
                            "boarding status must be Boarding or Day".into(),
                        ))
                    }
                };
                let student = NewStudent {
                    admission_number: adm.to_string(),
                    full_name: name.to_string(),
                    gender: None,
                    form_class: form.to_string(),
                    stream: optional_string(stream.to_string()),
                    boarding_status: boarding,
                    parent_name: None,
                    phone: optional_string(phone.to_string()),
                    upi: None,
                    academic_year: chrono::Utc::now().year(),
                };
                StudentService::new(&db).add(&actor, &student)?;
                Ok(())
            })();
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(()) => {
                        window.set_student_admission("".into());
                        window.set_student_name("".into());
                        window.set_student_form("".into());
                        window.set_student_stream("".into());
                        window.set_student_phone("".into());
                        window.set_status_message("Student saved.".into());
                        if let Ok(actor) = current_user(&session) {
                            refresh(&window, &db, &actor);
                        }
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_post_receipt(move |adm, reference, amount, paid_at, method| {
            let result = (|| -> AppResult<(String, String)> {
                let actor = current_user(&session)?;
                let student = StudentService::new(&db)
                    .search(&adm.to_string(), None, true)?
                    .into_iter()
                    .find(|student| student.admission_number.eq_ignore_ascii_case(adm.as_str()))
                    .ok_or_else(|| AppError::InvalidInput("active student was not found".into()))?;
                let method = match method.trim().to_ascii_lowercase().as_str() {
                    "bank_slip" | "bank" => PaymentMethod::BankSlip,
                    "mpesa" => PaymentMethod::Mpesa,
                    "cash" => PaymentMethod::Cash,
                    _ => {
                        return Err(AppError::InvalidInput(
                            "method must be bank_slip, mpesa, or cash".into(),
                        ))
                    }
                };
                let request = ReceiptRequest {
                    student_id: student.id,
                    reference: reference.to_string(),
                    amount: Decimal::from_str(&amount.to_string()).map_err(|_| {
                        AppError::InvalidInput("amount is not a valid KSh value".into())
                    })?,
                    paid_at: NaiveDate::parse_from_str(&paid_at.to_string(), "%Y-%m-%d")
                        .map_err(|_| AppError::InvalidInput("date must use YYYY-MM-DD".into()))?,
                    method,
                    payer_details: None,
                };
                let receipt = ReceiptService::new(&db).post(&actor, &request)?;
                Ok((
                    format!("Receipt {} posted successfully.", receipt.receipt_number),
                    receipt.id,
                ))
            })();
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok((message, receipt_id)) => {
                        window.set_receipt_reference("".into());
                        window.set_receipt_amount("".into());
                        window.set_status_message(message.into());
                        if let Ok(actor) = current_user(&session) {
                            refresh(&window, &db, &actor);
                        }
                        dispatch_receipt_confirmation(db.clone(), receipt_id, weak.clone());
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    fn dispatch_receipt_confirmation(
        database: Arc<Database>,
        receipt_id: String,
        window: slint::Weak<MainWindow>,
    ) {
        std::thread::spawn(move || {
            let result = (|| -> AppResult<Option<String>> {
                if !AppSettings::load(&database)?.confirmation_sms_enabled {
                    return Ok(None);
                }
                let (phone, student_name, admission, amount) = {
                    let connection = database.connection()?;
                    connection.query_row(
                        "SELECT s.phone,s.full_name,s.admission_number,r.amount_cents
                         FROM receipts r JOIN students s ON s.id=r.student_id WHERE r.id=?1",
                        [&receipt_id],
                        |row| {
                            Ok((
                                row.get::<_, Option<String>>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, i64>(3)?,
                            ))
                        },
                    )?
                };
                let phone = phone
                    .filter(|phone| !phone.trim().is_empty())
                    .ok_or_else(|| {
                        AppError::InvalidInput("student record has no parent phone number".into())
                    })?;
                let school = AppSettings::load(&database)?.school.name;
                let message = format!(
                    "Payment received for {student_name} ({admission}). Amount KSh {:.2}. Thank you, {school}.",
                    from_cents(amount),
                );
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| {
                        AppError::Integration(format!("could not start SMS worker: {e}"))
                    })?;
                runtime.block_on(SmsService::new(&database)?.send_payment_confirmation(
                    &UserContext::system(),
                    &phone,
                    &message,
                ))?;
                Ok(Some(
                    "Payment confirmation SMS accepted by the gateway.".into(),
                ))
            })();
            if let Err(error) = &result {
                eprintln!(
                    "Receipt {receipt_id} posted, but payment confirmation SMS failed: {error}"
                );
            }
            if let Err(error) = slint::invoke_from_event_loop(move || {
                if let Some(window) = window.upgrade() {
                    match result {
                        Ok(Some(message)) => window.set_status_message(message.into()),
                        Ok(None) => {}
                        Err(error) => window.set_status_message(
                            format!("Receipt posted; SMS confirmation failed: {error}").into(),
                        ),
                    }
                }
            }) {
                eprintln!("SMS confirmation status could not be returned to the UI: {error}");
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_import_bank_pdf(move |path, regex| {
            let result = (|| -> AppResult<()> {
                let actor = current_user(&session)?;
                let pattern = if regex.trim().is_empty() {
                    BankPattern::generic()
                } else {
                    BankPattern { name: "Configured pattern".into(), regex: regex.to_string() }
                };
                import_bank_pdf(&db, &actor, PathBuf::from(path.to_string()), &pattern)?;
                Ok(())
            })();
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(()) => {
                        match refresh_bank_entries(&window, &db) {
                            Ok(count) => window.set_status_message(format!("Imported and reviewed {count} bank entries. Check the match status below.").into()),
                            Err(error) => window.set_status_message(error.to_string().into()),
                        }
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_reconcile_entry(move |entry_id, auto_receipt| {
            let result = current_user(&session).and_then(|actor| {
                reconcile_entry(&db, &actor, &entry_id.to_string(), auto_receipt)
            });
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(ReconciliationMatch::Exact { receipt_id }) => {
                        window.set_status_message(
                            format!("Bank entry matched to receipt {receipt_id}.").into(),
                        );
                        if let Err(error) = refresh_bank_entries(&window, &db) {
                            window.set_status_message(error.to_string().into());
                        }
                    }
                    Ok(ReconciliationMatch::UnpostedCredit { .. }) => window.set_status_message(
                        "Valid student found. Choose Auto-receipt to post this bank credit.".into(),
                    ),
                    Ok(ReconciliationMatch::ManualReview { reason }) => window.set_status_message(
                        format!("Manual bursar review required: {reason}").into(),
                    ),
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_preview_reminders(move |template| {
            let result = prepare_sms_preview(&db, &template.to_string());
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok((count, sample)) => {
                        window.set_sms_recipient_count(count.to_string().into());
                        window.set_sms_preview_text(sample.into());
                        window.set_sms_confirmation_open(true);
                        window.set_status_message(
                            "Review the sample and recipient count, then confirm dispatch.".into(),
                        );
                    }
                    Err(error) => {
                        window.set_sms_confirmation_open(false);
                        window.set_status_message(error.to_string().into());
                    }
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_send_reminders(move |template| {
            let prepared = (|| -> AppResult<(UserContext, Vec<SmsRecipient>)> {
                Ok((current_user(&session)?, reminder_recipients(&db, &template.to_string())?))
            })();
            match prepared {
                Ok((actor, recipients)) => {
                    if let Some(window) = weak.upgrade() {
                        window.set_status_message(format!("Sending to {} recipients...", recipients.len()).into());
                    }
                    let db = db.clone();
                    let weak = weak.clone();
                    std::thread::spawn(move || {
                        let result = tokio::runtime::Builder::new_multi_thread().enable_all().build()
                            .map_err(|e| AppError::Integration(format!("could not start SMS worker: {e}")))
                            .and_then(|runtime| runtime.block_on(async {
                                SmsService::new(&db)?.send_template(&actor, &template.to_string(), &recipients).await
                            }));
                        if let Err(error) = slint::invoke_from_event_loop(move || {
                            if let Some(window) = weak.upgrade() {
                                match result {
                                    Ok(results) => {
                                        let sent = results.iter().filter(|(_, s)| *s == kikaifintech::messaging::SmsStatus::Sent).count();
                                        let failed = results.len() - sent;
                                        window.set_status_message(format!("{sent} messages accepted by the gateway; {failed} failed.").into());
                                    }
                                    Err(error) => window.set_status_message(error.to_string().into()),
                                }
                            }
                        }) {
                            eprintln!("SMS status could not be returned to the UI: {error}");
                        }
                    });
                }
                Err(error) => {
                    if let Some(window) = weak.upgrade() { window.set_status_message(error.to_string().into()); }
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_request_voucher(move |reference, payee, description, amount| {
            let result = (|| -> AppResult<String> {
                let actor = current_user(&session)?;
                let request = VoucherRequest {
                    reference: reference.to_string(),
                    payee: payee.to_string(),
                    description: description.to_string(),
                    amount: Decimal::from_str(&amount.to_string())
                        .map_err(|_| AppError::InvalidInput("voucher amount is invalid".into()))?,
                };
                VoucherService::new(&db).request(&actor, &request)?;
                Ok("Voucher request saved and awaiting Principal approval.".into())
            })();
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(message) => {
                        window.set_status_message(message.into());
                        if let Ok(actor) = current_user(&session) {
                            refresh(&window, &db, &actor);
                        }
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_decide_voucher(move |voucher_id, approve| {
            let result = current_user(&session).and_then(|actor| {
                VoucherService::new(&db).decide(&actor, &voucher_id.to_string(), approve)
            });
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(()) => {
                        window.set_status_message(if approve {
                            "Voucher approved.".into()
                        } else {
                            "Voucher rejected.".into()
                        });
                        if let Ok(actor) = current_user(&session) {
                            refresh(&window, &db, &actor);
                        }
                    }
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        window.on_export_report(move |path, format| {
            let output = PathBuf::from(path.to_string());
            let result = match format.as_str() {
                "csv" => export_balances_csv(&db, &output)
                    .map(|count| format!("Exported {count} student balances to CSV.")),
                "xlsx" => export_balances_xlsx(&db, &output)
                    .map(|count| format!("Exported {count} student balances to XLSX.")),
                _ => Err(AppError::InvalidInput("unsupported report format".into())),
            };
            if let Some(window) = weak.upgrade() {
                match result {
                    Ok(message) => window.set_status_message(message.into()),
                    Err(error) => window.set_status_message(error.to_string().into()),
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_export_student_template(move |path| {
            let path = PathBuf::from(path.to_string());
            let result = export_student_import_template(path);
            if let Some(window) = weak.upgrade() {
                window.set_status_message(match result {
                    Ok(()) => "Student XLSX import template created.".into(),
                    Err(error) => error.to_string().into(),
                });
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_create_account(move |username, display_name, role, password| {
            let result = (|| -> AppResult<()> {
                let actor = current_user(&session)?;
                let role = match role.trim().to_ascii_lowercase().as_str() {
                    "bursar" => Role::Bursar,
                    "accounts_clerk" => Role::AccountsClerk,
                    _ => {
                        return Err(AppError::InvalidInput(
                            "staff role must be bursar or accounts_clerk".into(),
                        ))
                    }
                };
                AuthenticationService::new(&db).create_account(
                    &actor,
                    &username.to_string(),
                    &display_name.to_string(),
                    role,
                    &password.to_string(),
                )?;
                Ok(())
            })();
            if let Some(window) = weak.upgrade() {
                window.set_new_account_password("".into());
                window.set_status_message(match result {
                    Ok(()) => "Staff account created.".into(),
                    Err(error) => error.to_string().into(),
                });
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_change_password(move |current_password, new_password| {
            let result = current_user(&session).and_then(|actor| {
                AuthenticationService::new(&db).change_password(
                    &actor,
                    &current_password.to_string(),
                    &new_password.to_string(),
                )
            });
            if let Some(window) = weak.upgrade() {
                window.set_current_password("".into());
                window.set_changed_password("".into());
                window.set_status_message(match result {
                    Ok(()) => "Password updated.".into(),
                    Err(error) => error.to_string().into(),
                });
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_save_school_settings(
            move |school, address, bank, account, paybill, academic_year, term, regex| {
                let result = (|| -> AppResult<()> {
                    let actor = current_user(&session)?;
                    let mut profile = AppSettings::load(&db)?.school;
                    profile.name = school.to_string();
                    profile.postal_address = address.to_string();
                    profile.bank_name = bank.to_string();
                    profile.bank_account = account.to_string();
                    profile.paybill = paybill.to_string();
                    profile.academic_year = academic_year.to_string().parse().map_err(|_| {
                        AppError::InvalidInput("academic year must be a four-digit year".into())
                    })?;
                    profile.term = term
                        .to_string()
                        .parse()
                        .map_err(|_| AppError::InvalidInput("term must be 1, 2, or 3".into()))?;
                    AppSettings::default().save_school_profile(&db, &actor, &profile)?;
                    if !regex.trim().is_empty() {
                        AppSettings::save_bank_pattern(&db, &actor, &regex.to_string())?;
                    }
                    Ok(())
                })();
                if let Some(window) = weak.upgrade() {
                    window.set_status_message(match result {
                        Ok(()) => {
                            if let Ok(settings) = AppSettings::load(&db) {
                                window.set_academic_year(
                                    settings.school.academic_year.to_string().into(),
                                );
                                window.set_current_term(settings.school.term.to_string().into());
                            }
                            "School settings saved.".into()
                        }
                        Err(error) => error.to_string().into(),
                    });
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_save_sms_config(
            move |provider, username, api_key, sender, endpoint, price| {
                let result = (|| -> AppResult<()> {
                    let actor = current_user(&session)?;
                    let provider = match provider.trim().to_ascii_lowercase().as_str() {
                        "africastalking" | "africa's talking" => SmsProvider::AfricasTalking,
                        "celcomhostpinnacle" | "celcom/hostpinnacle" => {
                            SmsProvider::CelcomHostPinnacle
                        }
                        "customrest" | "custom rest" => SmsProvider::CustomRest,
                        _ => return Err(AppError::InvalidInput(
                            "provider must be AfricasTalking, CelcomHostPinnacle, or CustomRest"
                                .into(),
                        )),
                    };
                    let config = SmsGatewayConfig {
                        provider,
                        username: username.to_string(),
                        sender_id: optional_string(sender.to_string()),
                        endpoint: optional_string(endpoint.to_string()),
                        price_per_segment: Decimal::from_str(&price.to_string()).map_err(|_| {
                            AppError::InvalidInput("SMS segment price is invalid".into())
                        })?,
                    };
                    SmsService::new(&db)?.save_config(&actor, &config, &api_key.to_string())
                })();
                if let Some(window) = weak.upgrade() {
                    window.set_status_message(match result {
                        Ok(()) => {
                            "SMS gateway configuration saved; the API key is encrypted.".into()
                        }
                        Err(error) => error.to_string().into(),
                    });
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_save_payment_config(
            move |consumer_key,
                  consumer_secret,
                  passkey,
                  shortcode,
                  relay_endpoint,
                  relay_secret,
                  callback_secret| {
                let result = (|| -> AppResult<()> {
                    let actor = current_user(&session)?;
                    let secrets = SecretSettings::new(&db);
                    for (key, value) in [
                        ("mpesa.consumer_key", consumer_key.to_string()),
                        ("mpesa.consumer_secret", consumer_secret.to_string()),
                        ("mpesa.passkey", passkey.to_string()),
                        ("mpesa.shortcode", shortcode.to_string()),
                        ("cloud.relay.endpoint", relay_endpoint.to_string()),
                        ("cloud.relay.secret", relay_secret.to_string()),
                        ("mpesa.callback_secret", callback_secret.to_string()),
                    ] {
                        if !value.trim().is_empty() {
                            secrets.save(&actor, key, &value)?;
                        }
                    }
                    Ok(())
                })();
                if let Some(window) = weak.upgrade() {
                    window.set_status_message(match result {
                        Ok(()) => {
                            "Payment and relay credentials saved in encrypted settings.".into()
                        }
                        Err(error) => error.to_string().into(),
                    });
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let db = database.clone();
        let session = session.clone();
        window.on_save_confirmation_sms(move |enabled| {
            let result = current_user(&session)
                .and_then(|actor| AppSettings::save_confirmation_sms(&db, &actor, enabled));
            if let Some(window) = weak.upgrade() {
                window.set_status_message(match result {
                    Ok(()) => "Payment confirmation SMS setting saved.".into(),
                    Err(error) => error.to_string().into(),
                });
            }
        });
    }

    {
        let weak = window.as_weak();
        let db = database;
        let session = session;
        window.on_seed_fees(move || {
            let result = current_user(&session).and_then(|actor| {
                if !matches!(actor.role, Role::Principal | Role::Bursar) {
                    return Err(AppError::PermissionDenied(
                        "only a Principal or Bursar can seed fee structures".into(),
                    ));
                }
                db.seed_2026_fee_structure()
            });
            if let Some(window) = weak.upgrade() {
                window.set_status_message(match result {
                    Ok(()) => "2026 fee schedule seeded.".into(),
                    Err(error) => error.to_string().into(),
                });
            }
        });
    }

    Ok(())
}

fn set_session(window: &MainWindow, user: &UserContext) {
    window.set_user_name(user.display_name.clone().into());
    window.set_user_role(user.role.as_str().into());
}

fn current_user(session: &Rc<RefCell<Option<UserContext>>>) -> AppResult<UserContext> {
    session
        .borrow()
        .clone()
        .ok_or(AppError::AuthenticationFailed)
}

fn refresh(window: &MainWindow, database: &Database, actor: &UserContext) {
    if let Err(error) = refresh_inner(window, database, actor) {
        window.set_status_message(format!("Could not refresh data: {error}").into());
    }
}

fn refresh_inner(window: &MainWindow, database: &Database, actor: &UserContext) -> AppResult<()> {
    let students = StudentService::new(database).search("", None, true)?;
    let rows = students
        .iter()
        .map(|student| {
            let balance = ReceiptService::new(database).balance_for_student(&student.id)?;
            Ok(StudentRow {
                admission: student.admission_number.clone().into(),
                name: student.full_name.clone().into(),
                form: student.form_class.clone().into(),
                balance: format!("{balance:.2}").into(),
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    window.set_students(ModelRc::new(VecModel::from(rows)));

    let recent_receipts = {
        let connection = database.connection()?;
        let mut statement = connection.prepare(
            "SELECT r.receipt_number,s.full_name,r.reference,r.amount_cents
             FROM receipts r JOIN students s ON s.id=r.student_id
             WHERE r.status='posted' ORDER BY r.created_at DESC LIMIT 10",
        )?;
        let mapped = statement.query_map([], |row| {
            Ok(ReceiptRow {
                number: row.get::<_, String>(0)?.into(),
                student: row.get::<_, String>(1)?.into(),
                reference: row.get::<_, String>(2)?.into(),
                amount: format!("KSh {:.2}", from_cents(row.get::<_, i64>(3)?)).into(),
            })
        })?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };
    window.set_recent_receipts(ModelRc::new(VecModel::from(recent_receipts)));

    let vouchers = VoucherService::new(database)
        .list(actor)?
        .into_iter()
        .map(|voucher| VoucherRow {
            id: voucher.id.into(),
            reference: voucher.reference.into(),
            payee: voucher.payee.into(),
            amount: from_cents(voucher.amount_cents).to_string().into(),
            status: voucher.status.into(),
        })
        .collect::<Vec<_>>();
    window.set_vouchers(ModelRc::new(VecModel::from(vouchers)));

    let connection = database.connection()?;
    let today = chrono::Utc::now().date_naive().to_string();
    let (collected, receipts): (i64, i64) = connection.query_row(
        "SELECT COALESCE(SUM(amount_cents),0),COUNT(*) FROM receipts
         WHERE paid_at=?1 AND status='posted'",
        [&today],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let outstanding: i64 = connection.query_row(
        "SELECT COALESCE(SUM(balance),0) FROM (
            SELECT COALESCE((SELECT SUM(c.amount_cents) FROM fee_charges c WHERE c.student_id=s.id),0)
                 -COALESCE((SELECT SUM(a.amount_cents) FROM receipt_allocations a JOIN receipts r ON r.id=a.receipt_id
                            WHERE r.student_id=s.id AND r.status='posted'),0) AS balance
            FROM students s WHERE s.active=1
         )",
        [],
        |r| r.get(0),
    )?;
    let active_count: i64 =
        connection.query_row("SELECT COUNT(*) FROM students WHERE active=1", [], |r| {
            r.get(0)
        })?;
    window.set_collected_today(format!("KSh {:.2}", from_cents(collected)).into());
    window.set_outstanding_total(format!("KSh {:.2}", from_cents(outstanding)).into());
    window.set_student_count(active_count.to_string().into());
    window.set_receipt_count(receipts.to_string().into());
    Ok(())
}

fn refresh_bank_entries(window: &MainWindow, database: &Database) -> AppResult<usize> {
    let rows = {
        let connection = database.connection()?;
        let mut statement = connection.prepare(
            "SELECT e.id,e.reference,e.amount_cents,COALESCE(e.payer_details,''),e.status,
                    CASE WHEN e.status='unmatched' AND e.admission_number IS NOT NULL
                         AND EXISTS(SELECT 1 FROM students s WHERE s.admission_number=e.admission_number COLLATE NOCASE AND s.active=1)
                         THEN 1 ELSE 0 END
             FROM bank_entries e ORDER BY e.rowid DESC LIMIT 200",
        )?;
        let mapped = statement.query_map([], |row| {
            Ok(BankRow {
                id: row.get::<_, String>(0)?.into(),
                reference: row.get::<_, String>(1)?.into(),
                amount: format!("KSh {:.2}", from_cents(row.get::<_, i64>(2)?)).into(),
                payer: row.get::<_, String>(3)?.into(),
                status: match row.get::<_, String>(4)?.as_str() {
                    "matched" => "Exact match".into(),
                    "posted" => "Auto-receipt posted".into(),
                    "reviewed" => "Reviewed".into(),
                    _ => "Unmatched".into(),
                },
                can_auto_receipt: row.get::<_, i64>(5)? == 1,
            })
        })?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };
    let count = rows.len();
    window.set_bank_entries(ModelRc::new(VecModel::from(rows)));
    Ok(count)
}

fn reminder_recipients(database: &Database, template: &str) -> AppResult<Vec<SmsRecipient>> {
    let settings = AppSettings::load(database)?;
    let connection = database.connection()?;
    let mut statement = connection.prepare(
        "SELECT s.admission_number,s.full_name,s.form_class,COALESCE(s.parent_name,''),COALESCE(s.phone,''),
            COALESCE((SELECT SUM(c.amount_cents) FROM fee_charges c WHERE c.student_id=s.id),0)
            -COALESCE((SELECT SUM(a.amount_cents) FROM receipt_allocations a JOIN receipts r ON r.id=a.receipt_id
                       WHERE r.student_id=s.id AND r.status='posted'),0)
         FROM students s WHERE s.active=1 AND trim(COALESCE(s.phone,''))<>'' ORDER BY s.form_class,s.admission_number",
    )?;
    let rows = statement.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    let mut recipients = Vec::new();
    for row in rows {
        let (adm, student, class, parent, phone, balance) = row?;
        if balance <= 0 {
            continue;
        }
        let values = BTreeMap::from([
            (
                "parent_name".to_owned(),
                if parent.is_empty() {
                    "Parent/Guardian".to_owned()
                } else {
                    parent
                },
            ),
            ("student_name".to_owned(), student),
            ("adm_no".to_owned(), adm.clone()),
            ("class".to_owned(), class),
            (
                "term_balance".to_owned(),
                format!("{:.2}", from_cents(balance)),
            ),
            ("school_name".to_owned(), settings.school.name.clone()),
            ("paybill".to_owned(), settings.school.paybill.clone()),
            ("account_no".to_owned(), adm),
        ]);
        kikaifintech::messaging::render_template(template, &values)?;
        recipients.push(SmsRecipient { phone, values });
    }
    Ok(recipients)
}

fn prepare_sms_preview(database: &Database, template: &str) -> AppResult<(usize, String)> {
    let recipients = reminder_recipients(database, template)?;
    if recipients.is_empty() {
        return Err(AppError::InvalidInput(
            "no active parents with a positive fee balance and phone number were found".into(),
        ));
    }
    let gateway = SmsService::new(database)?.config()?.ok_or_else(|| {
        AppError::Configuration("configure the SMS gateway before dispatch".into())
    })?;
    let sample = preview_sms(template, &recipients[0].values, gateway.price_per_segment)?;
    let text = format!(
        "Preview: {}\n{} characters · {} SMS page(s) · estimated KSh {:.2} per recipient",
        sample.message, sample.characters, sample.segments, sample.estimated_cost,
    );
    Ok((recipients.len(), text))
}

fn optional_string(value: String) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.trim().to_owned())
    }
}
