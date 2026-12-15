use super::{
    relational::{admin, validate},
    support,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn exercise(pool: &support::Database, m: &Value, p: &Value, s: &Value) {
    let run = |tool: &str, args: Value| {
        let v = pool.execute(p, s, tool, &args).unwrap();
        validate(tool, &v);
        v
    };
    let mut tables = BTreeMap::new();
    let mut args = json!({"page_size":50});
    let mut first = None;
    loop {
        let page = run("list_tables", args.clone());
        for t in page["tables"].as_array().unwrap() {
            assert!(
                tables
                    .insert(
                        format!(
                            "{}/{}",
                            t["schema"].as_str().unwrap(),
                            t["name"].as_str().unwrap()
                        ),
                        t["kind"].clone()
                    )
                    .is_none()
            );
        }
        let Some(token) = page["next_cursor"].as_str() else {
            break;
        };
        first.get_or_insert(token.to_owned());
        args["cursor"] = token.into();
    }
    for (name, kind) in [
        ("app/items", "table"),
        ("app/v", "view"),
        ("hidden/target", "table"),
        ("Dot.Schema/a.b", "table"),
        ("information_schema/TABLES", "system_view"),
    ] {
        assert_eq!(tables[name], kind);
    }
    assert!(!tables.contains_key("secret/hidden_rows") && !tables.contains_key("app/counter"));
    assert_eq!(
        pool.execute(
            p,
            s,
            "list_tables",
            &json!({"cursor":first.unwrap(),"schema":"app"})
        )
        .unwrap_err(),
        "STALE_CURSOR"
    );
    let table = |name: &str| run("describe_table", json!({"schema":"app","table":name}));
    let t = table("items");
    let columns = t["columns"].as_array().unwrap();
    let col = |name: &str| columns.iter().find(|c| c["name"] == name).unwrap();
    assert_eq!(columns.len(), 6);
    assert_eq!(col("id")["auto_increment"], true);
    assert!(!col("doubled")["generated"].is_null());
    assert!(
        col("updated")["on_update"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case("current_timestamp(3)")
    );
    assert_eq!(col("name")["default"], "'it''s'");
    assert_eq!(t["engine"], "InnoDB");
    assert_eq!(t["keys"].as_array().unwrap().len(), 2);
    assert_eq!(
        t["relationships"][0]["target"],
        json!({"name":"target","schema":"hidden"})
    );
    for (name, kind) in [
        ("items_target", "foreign"),
        ("items_amount", "check"),
        ("items_name", "unique"),
    ] {
        assert!(
            t["constraints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["name"] == name && c["kind"] == kind)
        );
    }
    let indexes = t["indexes"].as_array().unwrap();
    assert!(
        indexes
            .iter()
            .any(|c| c["name"] == "PRIMARY" && c["definition"].is_string())
    );
    assert!(
        indexes
            .iter()
            .any(|c| c["definition"] == "KEY `items_prefix` (`name`(4)) USING BTREE")
    );
    assert!(table("v")["view_definition"].is_string());
    for (schema, name) in [("app", "missing"), ("secret", "hidden_rows")] {
        assert_eq!(
            pool.execute(
                p,
                s,
                "describe_table",
                &json!({"schema":schema,"table":name})
            )
            .unwrap_err(),
            "PERMISSION_DENIED"
        );
    }
    let objects = run("list_objects", json!({"schema":"app","page_size":501}));
    let names = objects["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["kind"].as_str().unwrap(), o["name"].as_str().unwrap()))
        .collect::<Vec<_>>();
    let maria = m["driver"] == "mariadb";
    let mut expected = vec![
        ("function", "bump"),
        ("function", "double_it"),
        ("procedure", "report"),
    ];
    if maria {
        expected.insert(1, ("sequence", "counter"));
    }
    assert_eq!(names, expected);
    let page = run(
        "list_objects",
        json!({"schema":"app","kind":"function","page_size":1}),
    );
    assert_eq!(
        run(
            "list_objects",
            json!({"schema":"app","kind":"function","page_size":1,"cursor":page["next_cursor"]})
        )["objects"][0]["name"],
        "double_it"
    );
    let describe = |kind: &str, name: &str| {
        run(
            "describe_object",
            json!({"kind":kind,"schema":"app","name":name}),
        )
    };
    let f = describe("function", "double_it");
    let r = &f["routine"];
    assert_eq!(r["parameters"][0]["name"], "x");
    assert!(r["parameters"][0]["mode"].is_null());
    assert!(
        r["return_type"].is_string()
            && r["deterministic"] == true
            && r["sql_data_access"] == "no_sql"
            && r["security"] == "definer"
            && r["language"] == "sql"
    );
    if !maria {
        assert!(r["definition"].is_string());
    }
    let proc = describe("procedure", "report");
    assert_eq!(proc["routine"]["parameters"][1]["mode"], "out");
    assert!(proc["routine"]["return_type"].is_null());
    if maria {
        admin(
            m,
            "CREATE FUNCTION app.output_args(OUT answer INT, INOUT total INT) RETURNS INT DETERMINISTIC NO SQL RETURN 0;",
        );
        let out = describe("function", "output_args");
        assert_eq!(out["routine"]["parameters"][0]["mode"], "out");
        assert_eq!(out["routine"]["parameters"][1]["mode"], "inout");
        let seq = describe("sequence", "counter");
        assert!(
            seq["sequence"]["start"] == "5"
                && seq["sequence"]["increment"] == "2"
                && seq["sequence"]["cycle"] == false
        );
    }
    for (kind, name, code) in [
        ("routine", "bump", "INVALID_ARGUMENT"),
        ("type", "x", "INVALID_ARGUMENT"),
        ("function", "missing", "PERMISSION_DENIED"),
    ] {
        assert_eq!(
            pool.execute(
                p,
                s,
                "describe_object",
                &json!({"kind":kind,"schema":"app","name":name})
            )
            .unwrap_err(),
            code
        );
    }
    admin(
        m,
        "CREATE TABLE app.CaseThing(id INT, other INT, PRIMARY KEY(id,other)); CREATE TABLE app.casething(small_id INT PRIMARY KEY);",
    );
    let db = run("describe_database", json!({}));
    let schemas = db["schemas"].as_array().unwrap();
    assert_eq!(schemas.len(), 3);
    assert_eq!(db["driver"], m["driver"]);
    for name in ["hidden", "Dot.Schema"] {
        assert!(schemas.iter().any(|t| t["name"] == name));
    }
    let app = schemas.iter().find(|s| s["name"] == "app").unwrap();
    for name in ["items", "CaseThing", "casething"] {
        assert_eq!(
            app["indexes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| i["table"] == name && i["name"] == "PRIMARY")
                .count(),
            1
        );
    }
    let functions = app["functions"].as_array().unwrap();
    assert!(
        functions.contains(&json!({"name":"double_it"}))
            && !functions.contains(&json!({"name":"report"}))
    );
    assert_eq!(
        table("CaseThing")["keys"][0]["columns"],
        json!(["id", "other"])
    );
    if maria {
        assert!(
            app["sequences"]
                .as_array()
                .unwrap()
                .contains(&json!({"name":"counter"}))
        );
    }
}
