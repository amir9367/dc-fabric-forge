use crate::VerificationReport;
use std::fmt::Write;

impl VerificationReport {
    /// Renders a JUnit XML document compatible with GitHub Actions, GitLab CI, and Jenkins.
    pub fn to_junit_xml(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, r#"<?xml version="1.0" encoding="UTF-8"?>"#);
        let _ = writeln!(
            out,
            r#"<testsuite name="dc-fabric-forge:{}" tests="{}" failures="{}" errors="0">"#,
            xml_escape(&self.lab_name),
            self.checks.len(),
            self.failed
        );
        for c in &self.checks {
            let classname = format!("{}.{}", xml_escape(&c.suite), xml_escape(&c.target));
            let name = xml_escape(&c.check);
            if c.passed {
                let _ = writeln!(out, r#"  <testcase classname="{classname}" name="{name}" />"#);
            } else {
                let _ = writeln!(out, r#"  <testcase classname="{classname}" name="{name}">"#);
                let _ = writeln!(
                    out,
                    r#"    <failure message="{}">{}</failure>"#,
                    xml_escape(&c.detail),
                    xml_escape(&c.detail)
                );
                let _ = writeln!(out, r#"  </testcase>"#);
            }
        }
        let _ = writeln!(out, "</testsuite>");
        out
    }

    /// Renders a Markdown summary table suitable for `$GITHUB_STEP_SUMMARY` or PR comments.
    pub fn to_markdown_summary(&self) -> String {
        let mut out = String::new();
        let badge = if self.all_passed() { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "## Fabric Verification Report — `{}` (`{}`) — **{}**\n",
            self.lab_name, self.site_slug, badge
        );
        let _ = writeln!(
            out,
            "**Passed:** {} / {} | **Failed:** {}\n",
            self.passed,
            self.checks.len(),
            self.failed
        );
        let _ = writeln!(out, "| Suite | Target | Check | Status | Detail |");
        let _ = writeln!(out, "| :--- | :--- | :--- | :---: | :--- |");
        for c in &self.checks {
            let st = if c.passed { "PASS" } else { "**FAIL**" };
            let _ = writeln!(
                out,
                "| `{}` | `{}` | `{}` | {} | {} |",
                c.suite, c.target, c.check, st, c.detail
            );
        }
        out
    }
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use crate::{CheckResult, VerificationReport};

    #[test]
    fn exports_valid_junit_xml_and_markdown_summary() {
        let report = VerificationReport::from_checks(
            "dc-fabric".into(),
            "dc-west-01".into(),
            vec![
                CheckResult {
                    suite: "control-plane".into(),
                    target: "leaf-01".into(),
                    check: "bgp-underlay".into(),
                    passed: true,
                    detail: "2/2 established".into(),
                },
                CheckResult {
                    suite: "data-plane".into(),
                    target: "host-01".into(),
                    check: "l3-irb->host-02".into(),
                    passed: false,
                    detail: "timeout <2s> & dropped".into(),
                },
            ],
        );

        let xml = report.to_junit_xml();
        assert!(xml.contains(r#"tests="2" failures="1""#));
        assert!(xml.contains("&lt;2s&gt; &amp; dropped"));

        let md = report.to_markdown_summary();
        assert!(md.contains("**Passed:** 1 / 2 | **Failed:** 1"));
        assert!(md.contains("| `control-plane` | `leaf-01` | `bgp-underlay` | PASS |"));
    }
}
