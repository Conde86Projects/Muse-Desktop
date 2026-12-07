//! Registro de um teste de tela, passo a passo.
//!
//! O agente abre um teste (`test_start`), declara cada passo com o que espera ver (`test_step`),
//! age com as ferramentas de sempre e fecha o passo (`test_result`). O servidor guarda, por tentativa:
//! captura antes e depois, as acoes feitas, o tempo e o resultado. Repetir um passo com a mesma
//! descricao e uma nova tentativa do mesmo passo. A cada passo fechado, `report.md` e `report.json`
//! sao reescritos, entao um teste interrompido no meio ja deixa o relatorio ate onde foi.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

/// Teto de tentativas por passo: depois disso o agente deve parar e relatar.
pub const MAX_ATTEMPTS: usize = 10;

/// Pasta (dentro do diretorio dado) onde ficam as execucoes.
pub const TESTS_DIR: &str = ".muse-tests";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    /// O passo foi aberto mas ninguem disse como terminou (outro passo ou o fim do teste veio antes).
    NoResult,
}

impl Status {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pass" => Some(Status::Pass),
            "fail" => Some(Status::Fail),
            _ => None,
        }
    }
    fn code(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::NoResult => "no_result",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Status::Pass => "PASSOU",
            Status::Fail => "FALHOU",
            Status::NoResult => "SEM RESULTADO",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionRec {
    pub tool: String,
    pub summary: String,
    pub ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct Attempt {
    status: Status,
    observed: String,
    ms: u64,
    before: Option<String>,
    after: Option<String>,
    actions: Vec<ActionRec>,
}

#[derive(Debug, Clone)]
struct Step {
    description: String,
    expected: String,
    attempts: Vec<Attempt>,
}

struct Open {
    step: usize,
    started: Instant,
    before: Option<String>,
    actions: Vec<ActionRec>,
}

pub struct TestRun {
    dir: PathBuf,
    name: String,
    started_at: String,
    started: Instant,
    steps: Vec<Step>,
    open: Option<Open>,
    summary: Option<String>,
}

/// Nome seguro para pasta: letras, numeros, `-` e `_`; o resto vira `-`.
fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .take(40)
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "teste".to_string()
    } else {
        s
    }
}

/// Texto numa celula de tabela Markdown: sem quebra de linha nem barra vertical.
fn cell(text: &str) -> String {
    text.replace(['\r', '\n'], " ").replace('|', "/")
}

impl TestRun {
    pub fn create(base: &Path, name: &str) -> io::Result<Self> {
        let now = chrono::Local::now();
        let dir = base
            .join(TESTS_DIR)
            .join(format!("{}-{}", now.format("%Y%m%d-%H%M%S"), slug(name)));
        std::fs::create_dir_all(&dir)?;
        let run = Self {
            dir,
            name: name.trim().to_string(),
            started_at: now.to_rfc3339(),
            started: Instant::now(),
            steps: Vec::new(),
            open: None,
            summary: None,
        };
        run.write_reports()?;
        Ok(run)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn has_open_step(&self) -> bool {
        self.open.is_some()
    }

    fn save_image(&self, file: &str, jpeg: Option<Vec<u8>>) -> io::Result<Option<String>> {
        match jpeg {
            Some(bytes) => {
                std::fs::write(self.dir.join(file), bytes)?;
                Ok(Some(file.to_string()))
            }
            None => Ok(None),
        }
    }

    /// Abre um passo. Mesma descricao do passo anterior = nova tentativa dele. Um passo ainda aberto
    /// fecha como "sem resultado". Devolve (numero do passo, numero da tentativa), a partir de 1.
    pub fn begin_step(
        &mut self,
        description: &str,
        expected: &str,
        before_jpeg: Option<Vec<u8>>,
    ) -> io::Result<(usize, usize)> {
        if self.open.is_some() {
            self.close_open(Status::NoResult, "passo seguinte comecou sem resultado", None)?;
        }
        let description = description.trim();
        // Mesma descricao e nova tentativa so se a anterior nao passou: repetir um passo que deu
        // certo (ex.: "clicar em Proximo" varias vezes) e outro passo, nao esconde o resultado dele.
        let same = self.steps.last().is_some_and(|s| {
            s.description == description
                && s.attempts.last().is_some_and(|a| a.status != Status::Pass)
        });
        if same && self.steps.last().is_some_and(|s| s.attempts.len() >= MAX_ATTEMPTS) {
            return Err(io::Error::other(format!(
                "passo ja teve {MAX_ATTEMPTS} tentativas: encerre o teste e investigue o programa"
            )));
        }
        if !same {
            self.steps.push(Step {
                description: description.to_string(),
                expected: expected.trim().to_string(),
                attempts: Vec::new(),
            });
        }
        let step = self.steps.len() - 1;
        let attempt = self.steps[step].attempts.len() + 1;
        let before = self.save_image(
            &format!("step{:02}-try{attempt}-before.jpg", step + 1),
            before_jpeg,
        )?;
        self.open = Some(Open {
            step,
            started: Instant::now(),
            before,
            actions: Vec::new(),
        });
        Ok((step + 1, attempt))
    }

    /// Anota uma acao feita durante o passo aberto (sem passo aberto, ignora).
    pub fn log_action(&mut self, rec: ActionRec) {
        if let Some(open) = &mut self.open {
            open.actions.push(rec);
        }
    }

    fn close_open(
        &mut self,
        status: Status,
        observed: &str,
        after_jpeg: Option<Vec<u8>>,
    ) -> io::Result<Option<u64>> {
        let Some(open) = self.open.take() else {
            return Ok(None);
        };
        let ms = open.started.elapsed().as_millis() as u64;
        let attempt_n = self.steps[open.step].attempts.len() + 1;
        let after = self.save_image(
            &format!("step{:02}-try{attempt_n}-after.jpg", open.step + 1),
            after_jpeg,
        )?;
        self.steps[open.step].attempts.push(Attempt {
            status,
            observed: observed.trim().to_string(),
            ms,
            before: open.before,
            after,
            actions: open.actions,
        });
        self.write_reports()?;
        Ok(Some(ms))
    }

    /// Fecha o passo aberto com o resultado. `None` se nao havia passo aberto.
    pub fn end_step(
        &mut self,
        status: Status,
        observed: &str,
        after_jpeg: Option<Vec<u8>>,
    ) -> io::Result<Option<u64>> {
        self.close_open(status, observed, after_jpeg)
    }

    /// Encerra o teste: fecha o passo aberto (sem resultado) e grava o relatorio final.
    pub fn finish(&mut self, summary: &str) -> io::Result<()> {
        if self.open.is_some() {
            self.close_open(Status::NoResult, "teste terminou com o passo aberto", None)?;
        }
        let summary = summary.trim();
        if !summary.is_empty() {
            self.summary = Some(summary.to_string());
        }
        self.write_reports()
    }

    /// (passou, falhou, sem resultado), pelo resultado da ultima tentativa de cada passo.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut c = (0, 0, 0);
        for s in &self.steps {
            match s.attempts.last().map(|a| a.status) {
                Some(Status::Pass) => c.0 += 1,
                Some(Status::Fail) => c.1 += 1,
                _ => c.2 += 1,
            }
        }
        c
    }

    fn write_reports(&self) -> io::Result<()> {
        std::fs::write(self.dir.join("report.json"), self.to_json().to_string())?;
        std::fs::write(self.dir.join("report.md"), self.to_markdown())
    }

    fn to_json(&self) -> Value {
        let (pass, fail, none) = self.counts();
        let steps: Vec<Value> = self
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let attempts: Vec<Value> = s
                    .attempts
                    .iter()
                    .enumerate()
                    .map(|(k, a)| {
                        json!({
                            "attempt": k + 1,
                            "status": a.status.code(),
                            "observed": a.observed,
                            "duration_ms": a.ms,
                            "before": a.before,
                            "after": a.after,
                            "actions": a.actions.iter().map(|x| json!({
                                "tool": x.tool,
                                "summary": x.summary,
                                "duration_ms": x.ms,
                                "error": x.error,
                            })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                json!({
                    "step": i + 1,
                    "description": s.description,
                    "expected": s.expected,
                    "status": s.attempts.last().map_or("no_result", |a| a.status.code()),
                    "attempts": attempts,
                })
            })
            .collect();
        json!({
            "name": self.name,
            "started_at": self.started_at,
            "duration_ms": self.started.elapsed().as_millis() as u64,
            "finished": self.summary.is_some(),
            "summary": self.summary,
            "passed": pass,
            "failed": fail,
            "no_result": none,
            "steps": steps,
        })
    }

    fn to_markdown(&self) -> String {
        let (pass, fail, none) = self.counts();
        let mut md = format!("# Teste de tela: {}\n\n", cell(&self.name));
        md.push_str(&format!(
            "- Inicio: {}\n- Duracao: {:.1} s\n- Passos: {} passaram, {} falharam, {} sem resultado\n",
            self.started_at,
            self.started.elapsed().as_secs_f64(),
            pass,
            fail,
            none
        ));
        if let Some(s) = &self.summary {
            md.push_str(&format!("- Resumo: {}\n", cell(s)));
        }
        md.push_str("\n| # | Passo | Resultado | Tentativas | Tempo |\n|---|---|---|---|---|\n");
        for (i, s) in self.steps.iter().enumerate() {
            let last = s.attempts.last();
            let total: u64 = s.attempts.iter().map(|a| a.ms).sum();
            md.push_str(&format!(
                "| {} | {} | {} | {} | {:.1} s |\n",
                i + 1,
                cell(&s.description),
                last.map_or("SEM RESULTADO", |a| a.status.label()),
                s.attempts.len(),
                total as f64 / 1000.0
            ));
        }
        for (i, s) in self.steps.iter().enumerate() {
            md.push_str(&format!(
                "\n## Passo {}: {}\n\nEsperado: {}\n",
                i + 1,
                cell(&s.description),
                cell(&s.expected)
            ));
            for (k, a) in s.attempts.iter().enumerate() {
                md.push_str(&format!(
                    "\n### Tentativa {} - {} ({:.1} s)\n\nObservado: {}\n",
                    k + 1,
                    a.status.label(),
                    a.ms as f64 / 1000.0,
                    if a.observed.is_empty() { "-".to_string() } else { cell(&a.observed) }
                ));
                for x in &a.actions {
                    md.push_str(&format!(
                        "- `{}` {} ({} ms){}\n",
                        cell(&x.tool),
                        cell(&x.summary),
                        x.ms,
                        x.error.as_ref().map_or(String::new(), |e| format!(" - ERRO: {}", cell(e)))
                    ));
                }
                for (label, file) in [("Antes", &a.before), ("Depois", &a.after)] {
                    if let Some(f) = file {
                        md.push_str(&format!("\n{label}:\n\n![{label}]({f})\n"));
                    }
                }
            }
        }
        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base() -> PathBuf {
        let p = std::env::temp_dir().join(format!("muse-testrun-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn steps_attempts_and_reports_are_written_as_the_test_goes() {
        let base = temp_base();
        let mut run = TestRun::create(&base, "Login do Molaris / rapido").unwrap();
        assert!(run.dir().starts_with(base.join(TESTS_DIR)));
        // O relatorio ja existe antes do primeiro passo.
        assert!(run.dir().join("report.md").exists());

        assert_eq!(run.begin_step("abrir menu", "menu aberto", Some(vec![1, 2])).unwrap(), (1, 1));
        run.log_action(ActionRec { tool: "mouse_click".into(), summary: "clique em (3, 4)".into(), ms: 120, error: None });
        run.end_step(Status::Fail, "nada abriu", Some(vec![3])).unwrap();
        // Mesma descricao: nova tentativa do mesmo passo.
        assert_eq!(run.begin_step("abrir menu", "menu aberto", None).unwrap(), (1, 2));
        run.log_action(ActionRec { tool: "mouse_click".into(), summary: "clique em (5, 6)".into(), ms: 90, error: Some("fora da tela".into()) });
        run.end_step(Status::Pass, "menu aberto", None).unwrap();
        // Descricao nova: passo 2, aberto e deixado sem resultado.
        assert_eq!(run.begin_step("salvar", "arquivo salvo", None).unwrap(), (2, 1));
        run.finish("fim").unwrap();

        assert_eq!(run.counts(), (1, 0, 1));
        // Repetir um passo que PASSOU e um passo novo, nao outra tentativa dele.
        let mut again = TestRun::create(&base, "repete").unwrap();
        again.begin_step("proximo", "pagina 2", None).unwrap();
        again.end_step(Status::Pass, "ok", None).unwrap();
        assert_eq!(again.begin_step("proximo", "pagina 2", None).unwrap(), (2, 1));
        // Tentativas tem teto.
        let mut capped = TestRun::create(&base, "teto").unwrap();
        for _ in 0..MAX_ATTEMPTS {
            capped.begin_step("x", "y", None).unwrap();
            capped.end_step(Status::Fail, "", None).unwrap();
        }
        assert!(capped.begin_step("x", "y", None).is_err());
        // Texto livre nao cria titulo nem imagem falsos.
        let mut md = TestRun::create(&base, "md").unwrap();
        md.begin_step("a\n## falso", "b", None).unwrap();
        md.end_step(Status::Pass, "x\n![i](http://e)", None).unwrap();
        let text = std::fs::read_to_string(md.dir().join("report.md")).unwrap();
        assert!(!text.contains("\n## falso"));
        let json: Value = serde_json::from_str(&std::fs::read_to_string(run.dir().join("report.json")).unwrap()).unwrap();
        assert_eq!(json["steps"][0]["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(json["steps"][0]["attempts"][0]["status"], "fail");
        assert_eq!(json["steps"][0]["status"], "pass");
        assert_eq!(json["steps"][1]["status"], "no_result");
        assert_eq!(json["finished"], true);
        assert!(run.dir().join("step01-try1-before.jpg").exists());
        assert!(run.dir().join("step01-try1-after.jpg").exists());
        let md = std::fs::read_to_string(run.dir().join("report.md")).unwrap();
        assert!(md.contains("Tentativa 2 - PASSOU"));
        assert!(md.contains("ERRO: fora da tela"));
        assert!(md.contains("![Antes](step01-try1-before.jpg)"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn slug_and_cell_are_safe() {
        assert_eq!(slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(slug("   "), "teste");
        assert_eq!(cell("a|b\nc"), "a/b c");
    }

    #[test]
    fn ending_without_an_open_step_is_a_no_op() {
        let base = temp_base();
        let mut run = TestRun::create(&base, "x").unwrap();
        assert_eq!(run.end_step(Status::Pass, "", None).unwrap(), None);
        assert!(!run.has_open_step());
        let _ = std::fs::remove_dir_all(&base);
    }
}
