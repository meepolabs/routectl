//! The needs-attention list over a real build that left models out: each
//! failure is listed after a start and after a reload, clears once its model
//! loads, agrees with the Accounts view, and shows no planted text.

use super::*;
use crate::commands::doctor::daemon_attention::{DaemonAttention, parse as parse_list, render};
use crate::handlers::status::{DaemonMeta, StatusState, status_router};

const HEALTHY_VERDICT: &str = "All routes healthy";

/// The status surface of one running daemon over a rig's router, so its
/// recovery memory spans the rig's reloads.
struct Surface {
    state: Arc<StatusState>,
    meta: Arc<DaemonMeta>,
}

impl Surface {
    fn over(rig: &Rig) -> Self {
        Self::with_config(rig, None)
    }

    /// A surface whose doctor report reads the config file at `config`.
    fn with_config(rig: &Rig, config: Option<PathBuf>) -> Self {
        let meta = DaemonMeta::for_test();
        let app = AppState::for_test(Arc::clone(&rig.swap));
        let state = Arc::new(StatusState::from_app(&app, config, Arc::clone(&meta)));
        Self { state, meta }
    }

    async fn get(&self, route: &str) -> Value {
        let request = Request::get(route).body(Body::empty()).expect("a request");
        let reply = status_router()
            .with_state(Arc::clone(&self.state))
            .oneshot(request)
            .await
            .expect("infallible");
        assert_eq!(reply.status(), StatusCode::OK, "{route}");
        let bytes = to_bytes(reply.into_body(), usize::MAX).await.expect("body");
        serde_json::from_slice(&bytes).expect("JSON")
    }

    async fn attention(&self) -> Value {
        self.get("/status/attention").await
    }

    async fn verdict(&self) -> String {
        text(&self.attention().await["data"]["verdict"]["text"])
    }

    async fn items(&self) -> Vec<Value> {
        items_of(&self.attention().await)
    }

    /// The credential state Accounts gives each account.
    async fn accounts(&self) -> Vec<(String, String)> {
        self.get("/status/accounts").await["data"]["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .map(|row| (text(&row["account"]), text(&row["credential"]["state"])))
            .collect()
    }
}

fn items_of(envelope: &Value) -> Vec<Value> {
    envelope["data"]["items"].as_array().expect("items").clone()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("<not a string>").to_string()
}

fn keys(items: &[Value]) -> Vec<String> {
    items.iter().map(|item| text(&item["key"])).collect()
}

/// Two entries on the `codex` login, which has no account id: `codex-one`
/// takes its id from the login, `codex-two` from another one.
fn mixed_entries() -> String {
    one_codex_model("credential = \"oauth://codex\"")
        + &codex_entry(
            "codex-two",
            "credential = \"oauth://codex\"\naccount_id_ref = \"oauth://codex#good\"",
        )
        + &model("m-ok", "codex-two")
}

struct Listed {
    name: &'static str,
    extra: String,
    key: &'static str,
    cause: String,
    fix: Option<&'static str>,
    remediation: Option<&'static str>,
}

fn listed_cases() -> Vec<Listed> {
    let not_stored = |name, seat: &str, fix| Listed {
        name,
        extra: one_codex_model(&format!("credential = \"oauth://{seat}\"")),
        key: "model_not_loaded:codex-one/login_not_stored",
        cause: "this login is not stored".to_string(),
        fix: Some(fix),
        remediation: None,
    };
    let no_id = |name, extra| Listed {
        name,
        extra,
        key: "model_not_loaded:codex-one/no_account_id",
        cause: "no ChatGPT account id is recorded for this login".to_string(),
        fix: Some("routectl login codex"),
        remediation: None,
    };
    vec![
        not_stored(
            "a login that is not stored",
            "codex#work",
            "routectl login codex --label work",
        ),
        not_stored(
            "a label that needs quoting",
            "codex#my seat",
            "routectl login codex --label 'my seat'",
        ),
        Listed {
            name: "a key whose variable is unset",
            extra: chat_entry("one", &format!("env://{UNSET}")) + &model(FAILED, "one"),
            key: "model_not_loaded:one/env_not_set",
            cause: format!("env var {UNSET} not set"),
            fix: None,
            remediation: Some("set the variable where routectl runs, then restart routectl"),
        },
        no_id(
            "a login with no account id",
            one_codex_model("credential = \"oauth://codex\""),
        ),
        no_id("one of two models on a login", mixed_entries()),
    ]
}

fn assert_listed(case: &Listed, attention: &Value, at: &str) {
    let at = format!("{}, {at}", case.name);
    let items = items_of(attention);
    assert_eq!(keys(&items), [case.key], "{at}: {items:#?}");
    let item = &items[0];
    assert_eq!(item["state"], "active", "{at}");
    assert_eq!(item["subject"], FAILED, "{at}");
    assert_eq!(item["cause"], format!("Failed to load: {}", case.cause));
    assert_eq!(item["fix"], json!(case.fix), "{at}");
    assert_eq!(item["remediation"], json!(case.remediation), "{at}");
    let verdict = &attention["data"]["verdict"];
    assert_eq!(verdict["severity"], "degraded", "{at}");
    assert_eq!(
        verdict["text"],
        format!("{FAILED}: Failed to load: {}", case.cause),
        "{at}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_model_that_did_not_load_is_listed_after_a_start_and_a_reload_until_it_loads() {
    let logins = [HEALTHY_LOGIN, ("codex", None), ("codex#good", WITH_ID)];
    for case in listed_cases() {
        // Act
        let started = Rig::with_logins(&case.extra, &logins)
            .await
            .expect(case.name);
        let at_start = Surface::over(&started).attention().await;
        drop(started);
        let mut rig = Rig::with_logins("", &logins).await.expect(case.name);
        let surface = Surface::over(&rig);
        let before = surface.attention().await;
        rig.reload_config(&case.extra).await;
        let after_reload = surface.attention().await;
        rig.reload_config("").await;
        let cleared = surface.attention().await;

        // Assert
        assert_listed(&case, &at_start, "after a start");
        assert_eq!(items_of(&before), Vec::<Value>::new(), "{}", case.name);
        assert_listed(&case, &after_reload, "after a reload");
        let items = items_of(&cleared);
        assert_eq!(keys(&items), [case.key], "{}", case.name);
        assert_eq!(items[0]["state"], "recovered", "{}", case.name);
        assert_eq!(cleared["data"]["verdict"]["text"], HEALTHY_VERDICT);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_changed_login_clears_the_item_of_the_model_waiting_on_it() {
    // Arrange
    let extra = one_codex_model("credential = \"oauth://codex\"");
    let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN, ("codex", None)])
        .await
        .expect("starts");
    let surface = Surface::over(&rig);
    assert_eq!(surface.items().await[0]["state"], "active", "premise");

    // Act
    let logins = [HEALTHY_LOGIN, ("codex", WITH_ID)];
    write_private(&rig.credentials(), &credentials_text(&logins, "tok-2"));
    rig.reload_credentials().await;

    // Assert
    let items = surface.items().await;
    assert_eq!(keys(&items), ["model_not_loaded:codex-one/no_account_id"]);
    assert_eq!(items[0]["state"], "recovered");
    assert_eq!(surface.verdict().await, HEALTHY_VERDICT);
}

/// A login file moved aside while it is damaged changes why the model is not
/// loaded, twice over, and only the login stored in the end loads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_model_reads_recovered_only_once_it_loads_not_when_its_cause_changes() {
    // Arrange
    const UNREADABLE: &str = "model_not_loaded:codex-one/logins_unreadable";
    const NOT_STORED: &str = "model_not_loaded:codex-one/login_not_stored";
    let extra = one_codex_model("credential = \"oauth://codex\"");
    let rig = Rig::start(&extra, |path| {
        write_private(path, "{\"schema_version\": 1,");
    })
    .await
    .expect("starts");
    let surface = Surface::over(&rig);
    let listed = async || -> Vec<(String, String)> {
        let items = surface.items().await;
        let row = |item: &Value| (text(&item["key"]), text(&item["state"]));
        items.iter().map(row).collect()
    };
    let row = |key: &str, state: &str| (key.to_string(), state.to_string());

    // Act
    let damaged = listed().await;
    write_private(&rig.credentials(), &credentials_text(&[], "tok-2"));
    rig.reload_credentials().await;
    let emptied = listed().await;
    let logins = [HEALTHY_LOGIN, ("codex", WITH_ID)];
    write_private(&rig.credentials(), &credentials_text(&logins, "tok-3"));
    rig.reload_credentials().await;
    let stored = listed().await;

    // Assert
    assert_eq!(damaged, [row(UNREADABLE, "active")]);
    assert_eq!(emptied, [row(NOT_STORED, "active")]);
    assert_eq!(stored, [row(NOT_STORED, "recovered")]);
    assert!(rig.loaded().contains(&FAILED.to_string()));
}

/// Every account Accounts shows as not built has an item naming it, whatever
/// the cause, an `account_id_ref` fault included. The exception is a
/// credential on a login provider this build does not know: its item names
/// the provider entry and the model, and leaves the account out. A model that
/// failed on a login another model loaded from is listed though the login
/// reads usable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn every_account_that_did_not_build_is_named_by_an_item() {
    let extra = mixed_entries()
        + &codex_entry("stray", "credential = \"oauth://codex#nologin\"")
        + &model("m-stray", "stray")
        + &codex_entry(
            "borrowed",
            "credential = \"oauth://codex#own\"\naccount_id_ref = \"oauth://codex#absent\"",
        )
        + &model("m-borrowed", "borrowed")
        + &chat_entry("keyed", &format!("env://{UNSET}"))
        + &model("m-keyed", "keyed")
        + &chat_entry("filed", "file:///nonexistent/routectl-key")
        + &model("m-filed", "filed")
        + &codex_entry("mistyped", "credential = \"oauth://no-such-provider\"")
        + &model("m-mistyped", "mistyped");
    let logins = [
        HEALTHY_LOGIN,
        ("codex", None),
        ("codex#good", WITH_ID),
        ("codex#own", WITH_ID),
    ];
    let rig = Rig::with_logins(&extra, &logins).await.expect("starts");
    let surface = Surface::over(&rig);

    // Act
    let accounts = surface.accounts().await;
    let (unnamed, naming): (Vec<Value>, Vec<Value>) = surface
        .items()
        .await
        .into_iter()
        .partition(|item| item["account"].is_null());
    let mut named: Vec<String> = naming.iter().map(|item| text(&item["account"])).collect();

    // Assert
    let state_of = |wanted: &str| {
        let row = accounts.iter().find(|(account, _)| account == wanted);
        row.map(|(_, state)| state.as_str())
    };
    let mut not_built: Vec<String> = accounts
        .iter()
        .filter(|(_, state)| state == "not_built")
        .map(|(account, _)| account.clone())
        .collect();
    not_built.sort();
    assert_eq!(
        not_built,
        [
            "#filed",
            "#keyed",
            "codex#nologin",
            "codex#own",
            "no-such-provider"
        ]
    );
    assert_eq!(keys(&unnamed), ["model_not_loaded:mistyped/other"]);
    assert_eq!(unnamed[0]["targets"], json!(["m-mistyped"]));
    assert_eq!(state_of("codex"), Some("usable"), "{accounts:?}");
    named.sort();
    let mut expected = not_built;
    expected.retain(|account| account != "no-such-provider");
    expected.push("codex".to_string());
    expected.sort();
    assert_eq!(named, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_failing_refresh_is_listed_beside_the_model_only_when_the_login_serves_another() {
    let rows = [
        (
            "no model on the login loaded",
            one_codex_model("credential = \"oauth://codex#nologin\""),
            "codex#nologin",
            vec!["model_not_loaded:codex-one/login_not_stored"],
        ),
        (
            "another model on the login loaded",
            mixed_entries(),
            "codex",
            vec![
                "model_not_loaded:codex-one/no_account_id",
                "account_refresh_failing:codex",
            ],
        ),
    ];
    for (case, extra, login, expected) in rows {
        // Arrange
        let logins = [HEALTHY_LOGIN, ("codex", None), ("codex#good", WITH_ID)];
        let rig = Rig::with_logins(&extra, &logins).await.expect(case);
        let surface = Surface::over(&rig);
        assert_eq!(surface.items().await.len(), 1, "{case}: premise");

        // Act
        surface
            .meta
            .refresh_failures()
            .record_failure_for_tests(login, 0, "not_logged_in");

        // Assert
        assert_eq!(keys(&surface.items().await), expected, "{case}");
    }
}

/// A login file that cannot be read keeps two entries on two logins from
/// loading: an item each, beside the doctor's own about the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_damaged_login_file_lists_each_entry_beside_the_doctor_item() {
    // Arrange
    let extra = one_codex_model("credential = \"oauth://codex\"")
        + &codex_entry("codex-two", "credential = \"oauth://codex#two\"")
        + &model("m-two", "codex-two");
    let rig = Rig::start(&extra, |path| {
        write_private(path, "{\"schema_version\": 1,")
    })
    .await
    .expect("starts");
    let config = rig.dir.path().join("config.toml");
    std::fs::write(&config, config_text(&rig.dir, &extra)).expect("write config");

    // Act
    let items = Surface::with_config(&rig, Some(config)).items().await;

    // Assert
    assert_eq!(
        keys(&items),
        [
            "model_not_loaded:codex-one/logins_unreadable",
            "model_not_loaded:codex-two/logins_unreadable",
            "doctor_failure:auth/oauth credentials",
        ],
        "{items:#?}"
    );
    for (item, subject) in items.iter().zip([FAILED, "m-two"]) {
        assert_eq!(item["subject"], subject);
        assert_eq!(
            item["cause"],
            "Failed to load: the file with the stored logins could not be read"
        );
        assert_eq!(item["fix"], Value::Null);
        assert_eq!(
            item["remediation"],
            "repair that file, then restart routectl"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn planted_paths_addresses_and_keys_reach_neither_the_page_nor_the_doctor_block() {
    const IN_CREDENTIAL: &str = "sk-planted-provider";
    const IN_ID_REF: &str = "sk-planted-id-login";
    const PLANTED: [&str; 5] = [
        "planted-folder",
        "planted-host",
        "sk-planted-key",
        IN_ID_REF,
        IN_CREDENTIAL,
    ];
    // Arrange
    let entry = |name: &str, credential: &str| {
        chat_entry(name, credential).replace("http://127.0.0.1:9", "https://planted-host.invalid")
    };
    let extra = entry("one", "file:///nonexistent/planted-folder/key")
        + &model("m-file", "one")
        + &entry("two", "env://sk-planted-key")
        + &model("m-env", "two")
        + &codex_entry(
            "three",
            "credential = \"oauth://codex#good\"\n\
             account_id_ref = \"oauth://sk-planted-id-login\"",
        )
        + &model("m-login", "three")
        + &codex_entry("four", "credential = \"oauth://sk-planted-provider\"")
        + &model("m-provider", "four");
    assert!(PLANTED.iter().all(|planted| extra.contains(planted)));
    let logins = [HEALTHY_LOGIN, ("codex#good", WITH_ID)];
    let (rig, log) = routectl_testkit::capture_lines(Rig::with_logins(&extra, &logins)).await;
    let rig = rig.expect("starts");
    assert!(
        log.iter().any(|line| line.contains(PLANTED[0])),
        "control: the log names the path"
    );
    for (entry, planted) in [("three", IN_ID_REF), ("four", IN_CREDENTIAL)] {
        assert!(
            log.iter()
                .any(|line| line.contains(&format!("openai-responses provider `{entry}`"))),
            "control: the log has the line of {entry}: {log:#?}"
        );
        assert!(
            !log.iter().any(|line| line.contains(planted)),
            "{planted} in the log: {log:#?}"
        );
    }
    let surface = Surface::over(&rig);

    // Act
    let attention = surface.attention().await;
    let accounts = surface.get("/status/accounts").await;
    let list = parse_list(attention.to_string().as_bytes()).expect("the list reads");
    let block = render(&DaemonAttention {
        address: String::new(),
        schema_version: list.schema_version,
        as_of: list.as_of,
        data: list.data,
        list: list.list,
    })
    .join("\n");

    // Assert
    for model in ["m-file", "m-env", "m-login", "m-provider"] {
        assert!(block.contains(model), "control: {model} is listed: {block}");
    }
    let accounts = accounts.to_string();
    assert!(
        accounts.contains(IN_CREDENTIAL),
        "control: Accounts lists the login the credential names: {accounts}"
    );
    for planted in PLANTED {
        for shown in [&attention.to_string(), &block] {
            assert!(!shown.contains(planted), "{planted}: {shown}");
        }
        assert!(
            planted == IN_CREDENTIAL || !accounts.contains(planted),
            "{planted}: {accounts}"
        );
    }
}
