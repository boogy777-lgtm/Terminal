use std::io::Read;
fn bad(msg: &str) -> ! {
    eprintln!("invalid batch: {msg}");
    std::process::exit(2)
}
fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let rows = if args.is_empty() {
        tools_data_check::rows()
    } else if args == ["--stdin"] {
        let mut raw = Vec::new();
        std::io::stdin()
            .take(1_048_577)
            .read_to_end(&mut raw)
            .unwrap_or_else(|_| bad("read failure"));
        if raw.len() > 1_048_576 {
            bad("oversized")
        }
        let c = tools_data_check::contract();
        let vec: Vec<tools_data_check::Case> =
            serde_json::from_slice(&raw).unwrap_or_else(|_| bad("case schema"));
        let mut unique = std::collections::BTreeSet::new();
        if vec.is_empty()
            || vec
                .iter()
                .any(|r| r.id.is_empty() || !unique.insert(r.id.as_str()))
        {
            bad("missing or duplicate case ID")
        }
        vec.into_iter()
            .map(|t| {
                let a = tools_data_check::validate(&c, &t.tool, &t.row)
                    .err()
                    .unwrap_or("ok")
                    .to_owned();
                (t.tool, t.id, t.expected, a)
            })
            .collect()
    } else {
        eprintln!("usage: tools-data-check [--stdin]");
        std::process::exit(2)
    };
    let obj=rows.iter().map(|(tool,id,expected,actual)|serde_json::json!({"tool":tool,"id":id,"expected":expected,"actual":actual,"pass":expected==actual})).collect::<Vec<_>>();
    println!("{}", serde_json::to_string_pretty(&obj).unwrap());
    if rows.iter().any(|r| r.2 != r.3) {
        std::process::exit(1)
    }
}
