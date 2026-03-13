use std::path::PathBuf;

pub struct LaunchdService {
    pub label: String,
    pub program: String,
    pub arguments: Vec<String>,
    pub run_at_load: bool,
    pub keep_alive: bool,
    pub stdout_path: Option<PathBuf>,
    pub stderr_path: Option<PathBuf>,
}

pub fn render_plist(service: &LaunchdService) -> String {
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    xml.push_str("<plist version=\"1.0\">\n<dict>\n");

    push_key_string(&mut xml, "Label", &service.label);
    push_key_string(&mut xml, "Program", &service.program);

    xml.push_str("  <key>ProgramArguments</key>\n  <array>\n");
    xml.push_str(&format!(
        "    <string>{}</string>\n",
        escape_xml(&service.program)
    ));
    for argument in &service.arguments {
        xml.push_str(&format!("    <string>{}</string>\n", escape_xml(argument)));
    }
    xml.push_str("  </array>\n");

    push_key_bool(&mut xml, "RunAtLoad", service.run_at_load);
    push_key_bool(&mut xml, "KeepAlive", service.keep_alive);

    if let Some(path) = &service.stdout_path {
        push_key_string(&mut xml, "StandardOutPath", &path.display().to_string());
    }
    if let Some(path) = &service.stderr_path {
        push_key_string(&mut xml, "StandardErrorPath", &path.display().to_string());
    }

    xml.push_str("</dict>\n</plist>\n");
    xml
}

fn push_key_string(xml: &mut String, key: &str, value: &str) {
    xml.push_str(&format!(
        "  <key>{}</key>\n  <string>{}</string>\n",
        escape_xml(key),
        escape_xml(value)
    ));
}

fn push_key_bool(xml: &mut String, key: &str, value: bool) {
    xml.push_str(&format!("  <key>{}</key>\n", escape_xml(key)));
    xml.push_str(if value { "  <true/>\n" } else { "  <false/>\n" });
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_plist_includes_program_arguments() {
        let plist = render_plist(&LaunchdService {
            label: "com.example.portico".to_owned(),
            program: "/usr/local/bin/portico".to_owned(),
            arguments: vec!["daemon".to_owned(), "run".to_owned()],
            run_at_load: true,
            keep_alive: true,
            stdout_path: Some(PathBuf::from("/tmp/portico.out")),
            stderr_path: Some(PathBuf::from("/tmp/portico.err")),
        });

        assert!(plist.contains("<key>Label</key>"));
        assert!(plist.contains("<string>/usr/local/bin/portico</string>"));
        assert!(plist.contains("<string>daemon</string>"));
        assert!(plist.contains("<true/>"));
    }
}
