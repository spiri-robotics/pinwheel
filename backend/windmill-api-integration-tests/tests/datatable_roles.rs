//! Who may connect to a data table as which role, across the two shapes an entry can take: one
//! that owns its database, and a fork's pointer at it.

use serde_json::{json, Value};
use sqlx::{Pool, Postgres};

use windmill_test_utils::*;

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

fn authed(builder: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    builder.header("Authorization", format!("Bearer {token}"))
}

/// The `analytics` role's tenant list as stored, so a cascade can be observed directly.
async fn tenants(db: &Pool<Postgres>, w_id: &str) -> Vec<String> {
    let value: Option<Value> = sqlx::query_scalar(
        "SELECT datatable->'datatables'->'main'->'permissions'->'roles'->'role1'->'tenants'
         FROM workspace_settings WHERE workspace_id = $1",
    )
    .bind(w_id)
    .fetch_one(db)
    .await
    .unwrap();
    serde_json::from_value(value.unwrap_or(json!([]))).unwrap()
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn freeing_a_principal_takes_its_datatable_tenant(db: Pool<Postgres>) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    let base = format!("http://localhost:{port}/api/w/test-workspace");

    assert_eq!(
        tenants(&db, "test-workspace").await,
        vec!["u/test-user-2", "g/analysts", "f/finance"]
    );

    let resp = authed(
        client().delete(format!("{base}/groups/delete/analysts")),
        "SECRET_TOKEN",
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "delete group: {}", resp.text().await?);

    let resp = authed(
        client().delete(format!("{base}/folders/delete/finance")),
        "SECRET_TOKEN",
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "delete folder: {}", resp.text().await?);

    let resp = authed(
        client().delete(format!("{base}/users/delete/test-user-2")),
        "SECRET_TOKEN",
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "delete user: {}", resp.text().await?);

    // Leaving is the other way a membership ends, and there are two `/leave` routes — the one the
    // UI and the generated client call is this one. A tenant left behind here comes back with the
    // person on rejoin, or attaches to whoever takes the username next.
    sqlx::query(
        r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable,
             '{datatables,main,permissions,roles,role1,tenants}', '["u/test-user-3"]'::jsonb)
           WHERE workspace_id = 'test-workspace'"#,
    )
    .execute(&db)
    .await?;
    let resp = authed(
        client().post(format!("{base}/workspaces/leave")),
        "SECRET_TOKEN_3",
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "leave: {}", resp.text().await?);
    // Nothing left naming a principal that no longer exists: a later group or account reusing one
    // of those names must not inherit the access this one had.
    assert!(
        tenants(&db, "test-workspace").await.is_empty(),
        "leaving kept the tenant: {:?}",
        tenants(&db, "test-workspace").await
    );
    Ok(())
}




#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_fork_renaming_its_own_entry_leaves_the_governing_bookkeeping_alone(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    // The parent's migration definitions. A rename or delete through the fork's settings form
    // resolves through the pointer, so without a guard it would relabel or wipe these.
    sqlx::query(
        "INSERT INTO datatable_migrations (workspace_id, datatable, timestamp, name, code_up)
         VALUES ('test-workspace', 'main', 1, 'init', 'SELECT 1')",
    )
    .execute(&db)
    .await?;

    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/wm-fork-dt/workspaces/edit_datatable_config"
        )),
        "SECRET_TOKEN_2",
    )
    .json(&json!({
        "settings": {"datatables": {}},
        "renames": [],
        "deleted_datatables": ["main"]
    }))
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "{}", resp.text().await?);

    let left: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM datatable_migrations WHERE workspace_id = 'test-workspace'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(left, 1, "the fork's delete reached the parent's migrations");
    Ok(())
}







#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_rename_has_to_match_the_save_it_claims_to_describe(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    let url =
        format!("http://localhost:{port}/api/w/test-workspace/workspaces/edit_datatable_config");

    let instance =
        |path: &str| json!({"database": {"resource_type": "instance", "resource_path": path}});

    // Fork pointers are rewritten from the rename list, so a rename nobody performed moves every
    // fork of one data table onto another. `main` survives this save, so it was not renamed.
    let resp = authed(client().post(&url), "SECRET_TOKEN")
        .json(&json!({
            "settings": {"datatables": {"main": instance("dt_main"), "decoy": instance("dt_two")}},
            "renames": [{"from": "main", "to": "decoy"}],
            "deleted_datatables": []
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), 400, "a forged rename was accepted");

    let entry: Option<Value> = sqlx::query_scalar(
        "SELECT datatable->'datatables'->'main'->'reference' FROM workspace_settings
         WHERE workspace_id = $1",
    )
    .bind("wm-fork-dt")
    .fetch_one(&db)
    .await?;
    assert_eq!(
        entry.unwrap()["datatable"],
        "main",
        "the fork was repointed anyway"
    );

    // A swap is two renames whose sources and targets cross. It cannot be done one at a time —
    // `datatables` is keyed by name — so refusing it would be a regression, and applying the two
    // in order without a temporary name would carry `main`'s pointers back to `main`.
    let resp = authed(client().post(&url), "SECRET_TOKEN")
        .json(&json!({
            "settings": {"datatables": {"main": instance("dt_two"), "other": instance("dt_main")}},
            "renames": [{"from": "main", "to": "other"}, {"from": "other", "to": "main"}],
            "deleted_datatables": []
        }))
        .send()
        .await?;
    // `other` does not exist yet, so this particular pair is still refused — the swap shape is
    // covered by the pair below, which starts from two real data tables.
    assert_eq!(resp.status(), 400, "{}", resp.text().await?);

    sqlx::query(
        r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable, '{datatables,other}',
             '{"database": {"resource_type": "instance", "resource_path": "dt_two"}}'::jsonb)
           WHERE workspace_id = 'test-workspace'"#,
    )
    .execute(&db)
    .await?;

    let resp = authed(client().post(&url), "SECRET_TOKEN")
        .json(&json!({
            "settings": {"datatables": {"main": instance("dt_two"), "other": instance("dt_main")}},
            "renames": [{"from": "main", "to": "other"}, {"from": "other", "to": "main"}],
            "deleted_datatables": []
        }))
        .send()
        .await?;
    assert_eq!(
        resp.status(),
        200,
        "a swap was refused: {}",
        resp.text().await?
    );

    // The fork named `main`, which is now called `other`.
    let entry: Option<Value> = sqlx::query_scalar(
        "SELECT datatable->'datatables'->'main'->'reference' FROM workspace_settings
         WHERE workspace_id = $1",
    )
    .bind("wm-fork-dt")
    .fetch_one(&db)
    .await?;
    assert_eq!(
        entry.unwrap()["datatable"],
        "other",
        "the swap did not carry the pointer"
    );
    Ok(())
}

async fn database_exists(db: &Pool<Postgres>, name: &str) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(name)
            .fetch_one(db)
            .await?,
    )
}

async fn workspace_exists(db: &Pool<Postgres>, id: &str) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM workspace WHERE id = $1)")
            .bind(id)
            .fetch_one(db)
            .await?,
    )
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_data_table_under_roles_is_cloned_only_with_its_grants(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    // The database a fork's copy of `main` goes into is named after the fork. Every request below
    // is refused before it is created, so the cluster-wide name never collides with a sibling run.
    let target = "wm_fork_copy__main";
    let fork = |token: &str, forked: Value| {
        authed(
            client().post(format!(
                "http://localhost:{port}/api/w/test-workspace/workspaces/create_fork"
            )),
            token,
        )
        .json(&json!({"id": "wm-fork-copy", "name": "copy", "forked_datatables": [forked]}))
    };

    // Rows are a workspace admin's to copy, as they were before roles.
    let resp = fork(
        "SECRET_TOKEN_2",
        json!({"name": "main", "new_dbname": target, "fork_behavior": "schema_and_data"}),
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 403, "{}", resp.text().await?);
    assert!(!database_exists(&db, target).await?);

    // Even the schema alone lists every table, which a member covered by no role cannot read in
    // the parent.
    let resp = fork(
        "SECRET_TOKEN_3",
        json!({"name": "main", "new_dbname": target, "fork_behavior": "schema_only"}),
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 401, "{}", resp.text().await?);
    assert!(!database_exists(&db, target).await?);

    // Refused in the first phase too, before a git branch is created for a fork that cannot be.
    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/test-workspace/workspaces/create_workspace_fork_branch"
        )),
        "SECRET_TOKEN_3",
    )
    .json(
        &json!({"id": "wm-fork-copy", "name": "copy", "forked_datatables": [
            {"name": "main", "new_dbname": target, "fork_behavior": "schema_only"}
        ]}),
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 401, "{}", resp.text().await?);

    // A database the request did not create — whatever the data table, under roles or not — may be
    // a copy left behind by a deleted fork, which the entry would reach without its governance.
    let resp = fork(
        "SECRET_TOKEN",
        json!({"name": "other", "new_dbname": "wm_fork_copy__other"}),
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 400);
    assert!(
        resp.text().await?.contains("fork_behavior"),
        "a database the fork did not create was taken"
    );
    assert!(!workspace_exists(&db, "wm-fork-copy").await?);

    // The copy an admin asks for goes ahead in an edition that replays grants, and is refused
    // before any database exists in one that does not. The fixture's database does not exist, so
    // reading it fails either way — and leaves neither a database nor a fork behind.
    let resp = fork(
        "SECRET_TOKEN",
        json!({"name": "main", "new_dbname": target, "fork_behavior": "schema_only"}),
    )
    .send()
    .await?;
    assert_ne!(resp.status(), 200);
    let body = resp.text().await?;
    assert!(body.contains("Enterprise Edition"), "{body}");
    assert!(!database_exists(&db, target).await?);
    assert!(!workspace_exists(&db, "wm-fork-copy").await?);
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn rows_are_copied_by_a_role_holding_fork_data_except_under_roles(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    // Roles are cached process-wide by workspace id, and this test changes them: in a workspace
    // the other tests share, one running alongside would put back the roles it is replacing.
    sqlx::raw_sql(
        "INSERT INTO workspace (id, name, owner) VALUES ('dt-rows', 'dt-rows', 'test-user');
         INSERT INTO workspace_key (workspace_id, kind, key) VALUES ('dt-rows', 'cloud', 'test-key');
         INSERT INTO group_ (workspace_id, name, summary, extra_perms)
             VALUES ('dt-rows', 'all', 'All users', '{}');
         INSERT INTO usr (workspace_id, email, username, is_admin, role) VALUES
             ('dt-rows', 'test@windmill.dev', 'test-user', true, 'Admin'),
             ('dt-rows', 'test2@windmill.dev', 'test-user-2', false, 'User');
         INSERT INTO workspace_settings (workspace_id, datatable)
             SELECT 'dt-rows', jsonb_set(datatable, '{datatables,plain}',
                 '{\"database\": {\"resource_type\": \"instance\", \"resource_path\": \"dt_plain\"}}')
             FROM workspace_settings WHERE workspace_id = 'test-workspace'",
    )
    .execute(&db)
    .await?;
    let fork = |name: &str| {
        authed(
            client().post(format!(
                "http://localhost:{port}/api/w/dt-rows/workspaces/create_fork"
            )),
            "SECRET_TOKEN_2",
        )
        .json(
            &json!({"id": "wm-fork-rows", "name": "rows", "forked_datatables": [
                {"name": name, "new_dbname": format!("wm_fork_rows__{name}"),
                 "fork_behavior": "schema_and_data"}
            ]}),
        )
    };

    // A developer does not hold it unless a layer sets it.
    let resp = fork("plain").send().await?;
    assert_eq!(resp.status(), 403);
    assert!(resp.text().await?.contains("fork with data"));

    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/dt-rows/workspaces/role_overrides"
        )),
        "SECRET_TOKEN",
    )
    .json(&json!({"developer": {"capabilities": {"fork_data": true}}}))
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "{}", resp.text().await?);

    // Past the gate: the fixture's database does not exist, so the copy fails further on.
    let resp = fork("plain").send().await?;
    let status = resp.status();
    let body = resp.text().await?;
    assert_ne!(status, 403, "{body}");
    assert!(!body.contains("fork with data"), "{body}");

    // A copy made with Windmill's own login would hand over every row the grants withhold.
    let resp = fork("main").send().await?;
    assert_eq!(resp.status(), 403);
    assert!(resp.text().await?.contains("under roles"));
    assert!(!database_exists(&db, "wm_fork_rows__main").await?);
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_clone_takes_its_roles_from_the_data_table_it_was_cloned_from(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    sqlx::query(
        r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable, '{datatables,copy}', '{
               "database": {"resource_type": "instance", "resource_path": "wm_fork_dt__copy"},
               "governed_by": {"workspace_id": "test-workspace", "datatable": "main"},
               "forked_from": {}
           }'::jsonb) WHERE workspace_id = 'wm-fork-dt'"#,
    )
    .execute(&db)
    .await?;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    let fork = format!("http://localhost:{port}/api/w/wm-fork-dt/workspaces");

    // `test-user-2` administers the fork, and is only a tenant of `analytics` in the parent.
    let resp = authed(
        client().get(format!("{fork}/datatable_usable_roles/copy")),
        "SECRET_TOKEN_2",
    )
    .send()
    .await?;
    let body: Value = resp.json().await?;
    assert_eq!(body["roles"], json!(["analytics"]), "{body}");

    let resp = authed(
        client().get(format!("{fork}/datatable_permissions/copy")),
        "SECRET_TOKEN_2",
    )
    .send()
    .await?;
    let body: Value = resp.json().await?;
    assert_eq!(body["editable"], false, "{body}");
    assert_eq!(body["clone_of"]["workspace_id"], "test-workspace", "{body}");

    // Nobody changes a clone's roles, a superadmin included: they are the source's.
    for token in ["SECRET_TOKEN_2", "SECRET_TOKEN"] {
        let resp = authed(
            client().post(format!("{fork}/datatable_permissions/copy")),
            token,
        )
        .json(&json!({"permissioned": false}))
        .send()
        .await?;
        assert_eq!(resp.status(), 400, "{token} changed a clone's roles");
    }

    // A settings save cannot clear the link.
    let resp = authed(
        client().post(format!("{fork}/edit_datatable_config")),
        "SECRET_TOKEN_2",
    )
    .json(&json!({
        "settings": {"datatables": {"main": {}, "copy": {
            "database": {"resource_type": "instance", "resource_path": "wm_fork_dt__copy"}
        }}},
        "renames": [], "deleted_datatables": []
    }))
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "{}", resp.text().await?);
    let governed_by: Option<Value> = sqlx::query_scalar(
        "SELECT datatable->'datatables'->'copy'->'governed_by' FROM workspace_settings
         WHERE workspace_id = 'wm-fork-dt'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(governed_by.unwrap()["datatable"], "main");

    // Nor move it, a superadmin included: its grants were replayed into that database alone.
    let resp = authed(
        client().post(format!("{fork}/edit_datatable_config")),
        "SECRET_TOKEN",
    )
    .json(&json!({
        "settings": {"datatables": {"main": {}, "copy": {
            "database": {"resource_type": "instance", "resource_path": "wm_fork_dt__elsewhere"}
        }}},
        "renames": [], "deleted_datatables": []
    }))
    .send()
    .await?;
    assert_eq!(resp.status(), 400, "{}", resp.text().await?);

    // Nor reach its database through a second entry without roles, which would connect as `admin`.
    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/test-workspace/workspaces/edit_datatable_config"
        )),
        "SECRET_TOKEN",
    )
    .json(&json!({
        "settings": {"datatables": {
            "main": {"database": {"resource_type": "instance", "resource_path": "dt_main"}},
            "alias": {"database": {"resource_type": "instance", "resource_path": "wm_fork_dt__copy"}}
        }},
        "renames": [], "deleted_datatables": []
    }))
    .send()
    .await?;
    let status = resp.status();
    let body = resp.text().await?;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("without carrying those roles"), "{body}");
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_data_table_under_roles_is_not_copied_without_its_grants(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();

    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/test-workspace/workspaces/create_pg_database"
        )),
        "SECRET_TOKEN",
    )
    .json(&json!({"source": "datatable://main", "target_dbname": "wm_fork_dt_copy"}))
    .send()
    .await?;
    assert_eq!(resp.status(), 400);
    assert!(
        resp.text().await?.contains("under roles"),
        "the fork's database was created for a copy that cannot happen"
    );

    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/test-workspace/workspaces/import_pg_database"
        )),
        "SECRET_TOKEN",
    )
    .json(
        &json!({"source": "datatable://main", "target": "datatable://main",
                  "fork_behavior": "schema_only"}),
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 400);
    assert!(
        resp.text().await?.contains("under roles"),
        "the copy was refused for some other reason"
    );
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn data_tables_on_one_database_are_copied_together(db: Pool<Postgres>) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();
    let shared = json!({"database": {"resource_type": "instance", "resource_path": "dt_shared"}});
    sqlx::query(
        "UPDATE workspace_settings SET datatable = jsonb_set(jsonb_set(datatable,
             '{datatables,a}', $1), '{datatables,b}', $1) WHERE workspace_id = 'test-workspace'",
    )
    .bind(&shared)
    .execute(&db)
    .await?;

    // One copy is made for both, so it cannot be made two ways.
    let resp = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/test-workspace/workspaces/create_fork"
        )),
        "SECRET_TOKEN",
    )
    .json(
        &json!({"id": "wm-fork-pair", "name": "pair", "forked_datatables": [
            {"name": "a", "new_dbname": "wm_fork_pair__a", "fork_behavior": "schema_only"},
            {"name": "b", "new_dbname": "wm_fork_pair__b", "fork_behavior": "schema_and_data"}
        ]}),
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 400);
    assert!(resp.text().await?.contains("same database"));
    assert!(!database_exists(&db, "wm_fork_pair__a").await?);

    // A fork's entries sharing a copy each count as a use of it: dropped together, neither blocks
    // the other.
    let copy = json!({"database": {"resource_type": "instance", "resource_path": "wm_fork_dt__a"},
                      "forked_from": {"schema": {}}});
    sqlx::query(
        "UPDATE workspace_settings SET datatable = jsonb_build_object('datatables',
             jsonb_build_object('a', $1::jsonb, 'b', $1::jsonb)) WHERE workspace_id = 'wm-fork-dt'",
    )
    .bind(&copy)
    .execute(&db)
    .await?;
    sqlx::query(
        "UPDATE global_settings SET value = jsonb_set(value, '{databases,wm_fork_dt__a}',
             '{\"tag\": \"datatable\", \"workspace_id\": \"test-workspace\"}')
         WHERE name = 'custom_instance_pg_databases'",
    )
    .execute(&db)
    .await?;
    let errors: Vec<String> = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/wm-fork-dt/workspaces/drop_forked_datatable_databases"
        )),
        "SECRET_TOKEN",
    )
    .json(&json!({"datatable_names": ["a", "b"]}))
    .send()
    .await?
    .json()
    .await?;
    assert!(errors.is_empty(), "{errors:?}");
    let left: Value = sqlx::query_scalar(
        "SELECT datatable->'datatables' FROM workspace_settings WHERE workspace_id = 'wm-fork-dt'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(left, json!({}));

    // Clones on one resource share its copy too: dropping it for one would take the other's data.
    let copy = json!({"database": {"resource_type": "postgresql", "resource_path": "u/test-user/pg"},
                      "forked_from": {"schema": {}}});
    sqlx::query(
        "UPDATE workspace_settings SET datatable = jsonb_build_object('datatables',
             jsonb_build_object('a', $1::jsonb, 'b', $1::jsonb)) WHERE workspace_id = 'wm-fork-dt'",
    )
    .bind(&copy)
    .execute(&db)
    .await?;
    let errors: Vec<String> = authed(
        client().post(format!(
            "http://localhost:{port}/api/w/wm-fork-dt/workspaces/drop_forked_datatable_databases"
        )),
        "SECRET_TOKEN",
    )
    .json(&json!({"datatable_names": ["a"]}))
    .send()
    .await?
    .json()
    .await?;
    assert!(
        errors.len() == 1 && errors[0].contains("still used by data tables 'b'"),
        "{errors:?}"
    );
    Ok(())
}

/// The fork's `forked_from` for one of its entries; `None` whether it is absent or `null`.
async fn forked_from_of(db: &Pool<Postgres>, name: &str) -> Option<Value> {
    sqlx::query_scalar::<_, Option<Value>>(
        "SELECT datatable->'datatables'->$1::text->'forked_from'
         FROM workspace_settings WHERE workspace_id = 'wm-fork-dt'",
    )
    .bind(name)
    .fetch_one(db)
    .await
    .unwrap()
    .filter(|v| !v.is_null())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_clone_stamp_is_carried_but_its_schema_baseline_advances(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    // Whether an entry is a clone is what marks its database droppable, so a save can neither
    // stamp nor unstamp one. The schema baseline inside the stamp is what the fork's schema diff
    // advances after applying a change; dropping it would offer that same change again.
    sqlx::query(
        r#"UPDATE workspace_settings SET datatable = '{"datatables": {
             "clone": {"database": {"resource_type": "instance", "resource_path": "wm_fork_dt__clone"},
                       "forked_from": {"schema": {}}},
             "plain": {"database": {"resource_type": "instance", "resource_path": "dt_plain"}}}}'::jsonb
           WHERE workspace_id = 'wm-fork-dt'"#,
    )
    .execute(&db)
    .await?;
    let server = ApiServer::start(db.clone()).await?;
    let url = format!(
        "http://localhost:{}/api/w/wm-fork-dt/workspaces/edit_datatable_config",
        server.addr.port()
    );
    let clone_db = json!({"resource_type": "instance", "resource_path": "wm_fork_dt__clone"});
    let plain_db = json!({"resource_type": "instance", "resource_path": "dt_plain"});
    let baseline = json!({"schema": {"public": {"orders": {"id": "int4"}}}});

    let resp = authed(client().post(&url), "SECRET_TOKEN_2")
        .json(&json!({"settings": {"datatables": {
            "clone": {"database": clone_db, "forked_from": baseline},
            "plain": {"database": plain_db, "forked_from": {"schema": {}}}
        }}}))
        .send()
        .await?;
    assert_eq!(resp.status(), 200, "{}", resp.text().await?);
    assert_eq!(
        forked_from_of(&db, "clone").await,
        Some(baseline.clone()),
        "the schema diff's baseline did not advance"
    );
    assert_eq!(
        forked_from_of(&db, "plain").await,
        None,
        "a save stamped a clone"
    );

    let resp = authed(client().post(&url), "SECRET_TOKEN_2")
        .json(&json!({"settings": {"datatables": {
            "clone": {"database": clone_db}, "plain": {"database": plain_db}
        }}}))
        .send()
        .await?;
    assert_eq!(resp.status(), 200, "{}", resp.text().await?);
    assert_eq!(
        forked_from_of(&db, "clone").await,
        Some(baseline),
        "a save unstamped a clone"
    );
    Ok(())
}



#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_stored_name_containing_a_question_mark_resolves_as_itself(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    // Names could contain `?` before they were restricted, and such an entry is still stored.
    sqlx::query(
        "UPDATE workspace_settings
         SET datatable = jsonb_set(datatable, '{datatables,legacy?dt}', datatable->'datatables'->'main')
         WHERE workspace_id = 'test-workspace'",
    )
    .execute(&db)
    .await?;

    let resolve = |reference: &'static str| {
        let db = db.clone();
        async move {
            windmill_common::workspaces::parse_datatable_ref_for(&db, "test-workspace", reference)
                .await
        }
    };
    assert_eq!(resolve("legacy?dt").await?, ("legacy?dt".to_string(), None));
    assert_eq!(
        resolve("main?role=analytics").await?,
        ("main".to_string(), Some("analytics".to_string()))
    );
    assert!(
        resolve("main?dt").await.is_err(),
        "an unknown parameter was ignored"
    );

    sqlx::query(
        "UPDATE workspace_settings
         SET datatable = jsonb_set(datatable, '{datatables,main?role=analytics}', datatable->'datatables'->'main')
         WHERE workspace_id = 'test-workspace'",
    )
    .execute(&db)
    .await?;
    assert!(
        resolve("main?role=analytics").await.is_err(),
        "a reference naming both a stored data table and a role on another resolved to one of them"
    );
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_settings_save_dropping_a_governing_entry_names_the_forks_it_strands(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    // The whole map and no `deleted_datatables`, as a settings sync sends it.
    let resp = authed(
        client().post(format!(
            "http://localhost:{}/api/w/test-workspace/workspaces/edit_datatable_config",
            server.addr.port()
        )),
        "SECRET_TOKEN",
    )
    .json(&json!({ "settings": { "datatables": {} } }))
    .send()
    .await?;
    let status = resp.status();
    let body = resp.text().await?;
    assert_eq!(status, 200, "{body}");
    let result: Value = serde_json::from_str(&body)?;
    assert!(
        result["stranded_references"]
            .as_array()
            .is_some_and(|refs| refs.iter().any(|r| r["workspace_id"] == "wm-fork-dt")),
        "the fork left pointing at nothing was not named: {body}"
    );
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn an_entry_without_roles_cannot_newly_reach_a_database_under_roles(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    sqlx::query(
        r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable, '{datatables,other}',
             '{"database": {"resource_type": "instance", "resource_path": "dt_other"}}')
           WHERE workspace_id = 'test-workspace'"#,
    )
    .execute(&db)
    .await?;
    let server = ApiServer::start(db.clone()).await?;
    let port = server.addr.port();

    // Whole-map saves with no `renames`, as a settings sync sends them.
    let dt_main =
        json!({ "database": { "resource_type": "instance", "resource_path": "dt_main" } });
    let dt_other =
        json!({ "database": { "resource_type": "instance", "resource_path": "dt_other" } });
    for (case, w_id, datatables) in [
        (
            "a rename to a new name",
            "test-workspace",
            json!({ "main_renamed": dt_main, "other": dt_other }),
        ),
        (
            "an existing name repointed",
            "test-workspace",
            json!({ "other": dt_main }),
        ),
        (
            "another workspace's entry",
            "wm-fork-dt",
            json!({ "direct": dt_main }),
        ),
    ] {
        let resp = authed(
            client().post(format!(
                "http://localhost:{port}/api/w/{w_id}/workspaces/edit_datatable_config"
            )),
            "SECRET_TOKEN",
        )
        .json(&json!({ "settings": { "datatables": datatables } }))
        .send()
        .await?;
        let status = resp.status();
        let body = resp.text().await?;
        assert!(
            status == 400 && body.contains("which a data table under roles uses"),
            "{case} reached the database under roles without them ({status}): {body}"
        );
    }

    let still_governed: bool = sqlx::query_scalar(
        "SELECT (datatable->'datatables'->'main') ? 'permissions' FROM workspace_settings
         WHERE workspace_id = 'test-workspace'",
    )
    .fetch_one(&db)
    .await?;
    assert!(still_governed, "the refused save still took effect");
    Ok(())
}


#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn an_alias_saved_elsewhere_waits_for_roles_going_on_for_its_database(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    sqlx::query(
        r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable, '{datatables,other}',
             '{"database": {"resource_type": "instance", "resource_path": "dt_other"}}')
           WHERE workspace_id = 'test-workspace'"#,
    )
    .execute(&db)
    .await?;

    // Roles going on for `dt_other`, not committed yet: it holds only its own workspace's settings
    // row, so an alias saved from another workspace that looked for roles now would miss them.
    let enabling = {
        let mut tx = db.begin().await?;
        windmill_common::datatable_roles::lock_instance_databases_governance(
            &mut *tx,
            ["dt_other"],
        )
        .await?;
        sqlx::query(
            r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable,
                 '{datatables,other,permissions}',
                 '{"default_role": "admin", "roles": {"admin": {"tenants": ["*"]}}}')
               WHERE workspace_id = 'test-workspace'"#,
        )
        .execute(&mut *tx)
        .await?;
        tx
    };

    let server = ApiServer::start(db.clone()).await?;
    let url = format!(
        "http://localhost:{}/api/w/wm-fork-dt/workspaces/edit_datatable_config",
        server.addr.port()
    );
    let save = tokio::spawn(
        authed(client().post(&url), "SECRET_TOKEN")
            .json(&json!({ "settings": { "datatables": {
                "direct": { "database": { "resource_type": "instance", "resource_path": "dt_other" } }
            } } }))
            .send(),
    );
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !save.is_finished(),
        "an alias was saved while roles were going on for its database"
    );
    enabling.commit().await?;

    let resp = save.await??;
    let status = resp.status();
    let body = resp.text().await?;
    assert!(
        status == 400 && body.contains("which a data table under roles uses"),
        "the alias reached the database whose roles went on while it waited ({status}): {body}"
    );
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn a_fork_waits_for_a_rename_of_the_data_table_it_keeps(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    // A rename in flight holds the parent's settings row and moves only the pointers it can see; a
    // fork being created is invisible to it, so the fork has to read the name the rename commits.
    let mut renaming = db.begin().await?;
    sqlx::query(
        "SELECT 1 FROM workspace_settings WHERE workspace_id = 'test-workspace' FOR UPDATE",
    )
    .execute(&mut *renaming)
    .await?;
    sqlx::query(
        "UPDATE workspace_settings SET datatable = jsonb_set(datatable #- '{datatables,main}',
           '{datatables,renamed}', datatable->'datatables'->'main')
         WHERE workspace_id = 'test-workspace'",
    )
    .execute(&mut *renaming)
    .await?;

    let server = ApiServer::start(db.clone()).await?;
    let url = format!(
        "http://localhost:{}/api/w/test-workspace/workspaces/create_fork",
        server.addr.port()
    );
    let fork = tokio::spawn(
        authed(client().post(&url), "SECRET_TOKEN")
            .json(&json!({ "id": "wm-fork-race", "name": "race", "color": "#0000ff" }))
            .send(),
    );
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !fork.is_finished(),
        "the fork copied the parent's data tables while a rename held them"
    );
    renaming.commit().await?;

    let resp = fork.await??;
    assert!(resp.status().is_success(), "{}", resp.text().await?);
    let datatables: Option<Value> = sqlx::query_scalar(
        "SELECT datatable->'datatables' FROM workspace_settings WHERE workspace_id = 'wm-fork-race'",
    )
    .fetch_one(&db)
    .await?;
    let datatables = datatables.unwrap();
    assert_eq!(
        datatables["renamed"]["reference"],
        json!({ "workspace_id": "test-workspace", "datatable": "renamed" }),
        "{datatables}"
    );
    Ok(())
}

async fn enable_migrations_on_main(db: &Pool<Postgres>) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE workspace_settings
         SET datatable = jsonb_set(datatable, '{datatables,main,migrations_enabled}', 'true')
         WHERE workspace_id = 'test-workspace'",
    )
    .execute(db)
    .await?;
    Ok(())
}


#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn an_operator_neither_writes_nor_runs_a_migration(db: Pool<Postgres>) -> anyhow::Result<()> {
    initialize_tracing().await;
    enable_migrations_on_main(&db).await?;
    // Off roles, where every role check passes everyone, so only the operator guard is left to
    // refuse.
    sqlx::query(
        "UPDATE workspace_settings SET datatable = datatable #- '{datatables,main,permissions}'
         WHERE workspace_id = 'test-workspace'",
    )
    .execute(&db)
    .await?;
    // A token of its own: the auth cache is process-wide, and the other tests here authenticate
    // `SECRET_TOKEN_3` in this workspace as a non-operator.
    sqlx::raw_sql(
        "UPDATE usr SET operator = true, role = 'Operator'
         WHERE workspace_id = 'test-workspace' AND username = 'test-user-3';
         INSERT INTO token (token_hash, token_prefix, token, email, label, super_admin)
         VALUES (encode(sha256('DT_OPERATOR_TOKEN'::bytea), 'hex'), 'DT_OPERATO',
                 'DT_OPERATOR_TOKEN', 'test3@windmill.dev', 'operator', false);",
    )
    .execute(&db)
    .await?;
    let server = ApiServer::start(db.clone()).await?;
    let base = format!(
        "http://localhost:{}/api/w/test-workspace/workspaces",
        server.addr.port()
    );
    let migration = json!({"timestamp": 20260101000000i64, "name": "m", "code_up": "SELECT 1"});

    for request in [
        client()
            .post(format!("{base}/create_datatable_migration/main"))
            .json(&migration),
        client()
            .post(format!("{base}/upsert_datatable_migration/main"))
            .json(&migration),
        client().delete(format!(
            "{base}/delete_datatable_migration/main/20260101000000"
        )),
        client().post(format!("{base}/run_datatable_migrations/main")),
        client().post(format!("{base}/rollback_datatable_migrations/main")),
        client().post(format!("{base}/generate_initial_datatable_migration/main")),
    ] {
        let resp = authed(request, "DT_OPERATOR_TOKEN").send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        assert!(
            status == 403 && text.contains("Your role cannot"),
            "{status}: {text}"
        );
    }

    // The same write from a developer is accepted: what refused the operator is theirs alone.
    let resp = authed(
        client()
            .post(format!("{base}/upsert_datatable_migration/main"))
            .json(&migration),
        "SECRET_TOKEN_2",
    )
    .send()
    .await?;
    assert_eq!(resp.status(), 200, "{}", resp.text().await?);
    Ok(())
}

const ENTERPRISE_REFUSAL: &str = "Data table roles are a Windmill Enterprise Edition feature";

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn every_roles_route_is_an_enterprise_feature(db: Pool<Postgres>) -> anyhow::Result<()> {
    initialize_tracing().await;
    let server = ApiServer::start(db.clone()).await?;
    let api = format!("http://localhost:{}/api", server.addr.port());
    let dt = format!("{api}/w/test-workspace/workspaces");

    for (method, url, body) in [
        (
            reqwest::Method::GET,
            format!("{api}/settings/datatable_roles"),
            None,
        ),
        (
            reqwest::Method::POST,
            format!("{api}/settings/datatable_roles"),
            Some(json!({ "name": "wmtest_ce" })),
        ),
        (
            reqwest::Method::POST,
            format!("{api}/settings/datatable_roles/role1"),
            Some(json!({ "enabled": false })),
        ),
        (
            reqwest::Method::DELETE,
            format!("{api}/settings/datatable_roles/role1"),
            None,
        ),
        (
            reqwest::Method::GET,
            format!("{dt}/datatable_permissions/main"),
            None,
        ),
        (
            reqwest::Method::POST,
            format!("{dt}/datatable_permissions/main"),
            Some(json!({ "permissioned": false })),
        ),
        (
            reqwest::Method::GET,
            format!("{dt}/datatable_usable_roles/main"),
            None,
        ),
    ] {
        let mut request = authed(client().request(method.clone(), &url), "SECRET_TOKEN");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let resp = request.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        assert!(
            status == 400 && text.contains(ENTERPRISE_REFUSAL),
            "{method} {url} answered {status}: {text}"
        );
    }

    // Refused, not acted on: the catalog row and the data table's roles are where they were.
    let untouched: (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM datatable_role),
                (datatable->'datatables'->'main') ? 'permissions'
         FROM workspace_settings WHERE workspace_id = 'test-workspace'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(untouched, (1, true));
    Ok(())
}

#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn without_the_enterprise_edition_a_data_table_under_roles_is_refused_a_connection(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    use windmill_common::workspaces::{get_datatable_resource_from_db, DatatableAccess};
    initialize_tracing().await;

    // Saved under roles, as an enterprise build left it: refused whoever asks, never `admin`.
    for access in [DatatableAccess::Unchecked, DatatableAccess::NoIdentity] {
        let err = get_datatable_resource_from_db(&db, "test-workspace", "main", None, access)
            .await
            .expect_err("a data table under roles resolved");
        assert!(err.to_string().contains(ENTERPRISE_REFUSAL), "{err}");
    }

    // Not under roles, it resolves as it always has, including when `admin` is named — which every
    // migration does; naming any other role on it is refused.
    sqlx::query(
        "UPDATE workspace_settings SET datatable = datatable #- '{datatables,main,permissions}'
         WHERE workspace_id = 'test-workspace'",
    )
    .execute(&db)
    .await?;
    for role in [None, Some("admin")] {
        let resolved = get_datatable_resource_from_db(
            &db,
            "test-workspace",
            "main",
            role,
            DatatableAccess::NoIdentity,
        )
        .await?;
        assert_eq!(resolved["dbname"], "dt_main", "{resolved}");
    }
    let err = get_datatable_resource_from_db(
        &db,
        "test-workspace",
        "main",
        Some("analytics"),
        DatatableAccess::Unchecked,
    )
    .await
    .expect_err("a named role resolved");
    assert!(err.to_string().contains(ENTERPRISE_REFUSAL), "{err}");
    Ok(())
}

/// A save blocked on an instance database's lock is not a user of it until it commits one: the
/// cleanup for a database whose setup failed lets that save through and reads what it left.
#[sqlx::test(migrations = "../migrations", fixtures("base", "datatable_roles"))]
async fn cleanup_waits_out_a_save_racing_it_for_an_instance_database(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    initialize_tracing().await;
    let key = "instance_database:dt_probe";

    // Queues cleanup behind `holder`, then a save behind cleanup, so cleanup takes the lock with
    // the save already waiting on it — the ordering the waiter check is for.
    let race = |commit: bool| {
        let db = db.clone();
        async move {
            let mut holder = db.acquire().await?;
            sqlx::query("SELECT pg_advisory_lock(hashtext($1))")
                .bind(key)
                .execute(&mut *holder)
                .await?;

            let cleanup = tokio::spawn({
                let db = db.clone();
                async move { windmill_common::drop_unused_instance_database(&db, "dt_probe").await }
            });
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;

            let save = tokio::spawn({
                let db = db.clone();
                async move {
                    let mut tx = db.begin().await?;
                    windmill_common::lock_instance_databases(&mut tx, ["dt_probe"]).await?;
                    sqlx::query(
                        r#"UPDATE workspace_settings SET datatable = jsonb_set(datatable,
                             '{datatables,probe}',
                             '{"database": {"resource_type": "instance", "resource_path": "dt_probe"}}')
                           WHERE workspace_id = 'test-workspace'"#,
                    )
                    .execute(&mut *tx)
                    .await?;
                    if commit {
                        tx.commit().await?;
                    } else {
                        tx.rollback().await?;
                    }
                    Ok::<_, anyhow::Error>(())
                }
            });
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;

            sqlx::query("SELECT pg_advisory_unlock(hashtext($1))")
                .bind(key)
                .execute(&mut *holder)
                .await?;
            save.await??;
            Ok::<_, anyhow::Error>(cleanup.await??)
        }
    };

    assert!(
        matches!(race(false).await?, windmill_common::Cleanup::Dropped),
        "a save that rolled back kept the database, whose name then blocks every retry"
    );
    let kept = race(true).await?;
    let windmill_common::Cleanup::InUse(users) = kept else {
        anyhow::bail!("the database was dropped under a save that committed a reference to it")
    };
    assert_eq!(users, vec!["test-workspace".to_string()]);
    Ok(())
}


