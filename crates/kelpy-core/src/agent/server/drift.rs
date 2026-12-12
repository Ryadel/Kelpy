//! What Kelpy expects to find on the server after the changes it made and checked (its records), and the
//! differences found since.
//!
//! The records are checked when Kelpy starts and before each answer, at most once a minute: a difference is noted
//! once, shown to the administrator and told to the model, never reverted by itself. The administrator accepts it,
//! and it is expected from then on, or puts Kelpy's version back.
//!
//! The records are also written for people to read, as the memory page `server.md`. The page is a record itself: an
//! edit made outside Kelpy is a difference like any other, and the page is not written again until it is settled.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kelpy_common::{lock, utc};
use kelpy_storage::{Difference, Record, RecordKind, Settled};
use kelpy_tools::{Recorded, RecordedKind};
use serde::Serialize;

use super::{Server, kind_word};
use crate::agent::AgentError;
use crate::events::Event;

/// How often the records are checked at most, before answers.
const CHECK_EVERY: Duration = Duration::from_secs(60);
/// The most of the differences told to the model.
const MAX_NOTES: usize = 12 << 10;
/// The most of one difference's diff told to the model.
const MAX_NOTE: usize = 3 << 10;

/// A difference as the administrator sees it.
#[derive(Debug, Clone, Serialize)]
pub struct DifferenceView {
    pub id: i64,
    pub kind: RecordKind,
    pub subject: String,
    pub expected: String,
    pub found: String,
    /// For a file whose content may be shown, what changed, as a unified diff.
    pub diff: Option<String>,
    pub found_at: i64,
    pub recorded_at: i64,
    /// Whether Kelpy can put its version back: a file whose content it kept.
    pub can_put_back: bool,
}

impl Server {
    /// Saves what a change of the action `action_id` left, as Kelpy expects to find it from now on.
    pub(in crate::agent) async fn record(
        &self,
        action_id: i64,
        records: Vec<Recorded>,
    ) -> Result<(), AgentError> {
        if records.is_empty() {
            return Ok(());
        }
        for record in records.iter().filter(|record| record.secret) {
            self.executor.hold(PathBuf::from(&record.subject));
        }
        self.store
            .call(move |store| {
                for record in &records {
                    store.record(
                        kind(record.kind),
                        &record.subject,
                        &record.state,
                        record.content.as_deref(),
                        record.secret,
                        Some(action_id),
                    )?;
                }
                Ok(())
            })
            .await?;
        self.write_page().await;
        Ok(())
    }

    /// Writes the records as the memory page `server.md`, unless it was edited outside Kelpy: that is noted as a
    /// difference, to settle first. Best effort: the records stay in the database whatever happens to the page.
    ///
    /// The memory is held for writing throughout, against the other Kelpys sharing it too: the records are read
    /// once it is held, and what the page holds is recorded before it is let go.
    async fn write_page(&self) {
        let Ok(writing) = kelpy_tools::memory::writing(&self.memory).await else {
            return;
        };
        let path = self
            .memory
            .join(format!("{}.md", kelpy_tools::memory::SERVER_PAGE));
        let subject = path.to_string_lossy().into_owned();
        let Ok((records, differences)) = self
            .store
            .call(|store| Ok((store.records()?, store.differences()?)))
            .await
        else {
            return;
        };
        if differences
            .iter()
            .any(|difference| difference.record.subject == subject)
        {
            return;
        }
        let own = records.iter().find(|record| record.subject == subject);
        let turn = match own {
            Some(own) => self.turn(own.id).await,
            None => None,
        };
        let now = self
            .executor
            .observe(RecordedKind::File, &subject)
            .await
            .ok();
        if let (Some(own), Some(now)) = (own, &now)
            && now.state != own.expected
            && now.state != "missing"
        {
            // Edited since Kelpy wrote it.
            let (own, state, content) = (own.clone(), now.state.clone(), now.content.clone());
            if let Some(turn) = turn
                && let Ok(true) = self
                    .store
                    .call(move |store| store.found(&own, turn, &state, content.as_deref()))
                    .await
            {
                self.events.publish(Event::DifferencesChanged);
            }
            return;
        }
        let others: Vec<&Record> = records
            .iter()
            .filter(|record| record.subject != subject)
            .collect();
        let page = page(&others, &differences);
        if now.as_ref().and_then(|now| now.content.as_deref()) == Some(page.as_str()) {
            return;
        }
        if kelpy_tools::memory::write_server_page(&self.memory, &page, &writing)
            .await
            .is_err()
        {
            return;
        }
        let state = kelpy_tools::change::digest(&page);
        let _ = self
            .store
            .call(move |store| {
                store.record(RecordKind::File, &subject, &state, Some(&page), false, None)
            })
            .await;
    }

    /// Checks every record against the server, unless it was checked less than a minute ago and not `now`. A
    /// difference is noted once; one gone is forgotten. The interfaces are told when they changed. What is found is
    /// noted only if the record is still the one read here and no observation of it started later was noted: other
    /// Kelpys sharing the records may be checking at once.
    pub(in crate::agent) async fn check(&self, now: bool) -> Result<(), AgentError> {
        let _checking = self.checking.lock().await;
        if !now && lock(&self.checked).is_some_and(|checked| checked.elapsed() < CHECK_EVERY) {
            return Ok(());
        }
        let records = self.store.call(|store| store.records()).await?;
        let mut changed = false;
        // The files Kelpy wrote secrets into stay kept from the model, after a restart too.
        for record in records.iter().filter(|record| record.secret) {
            self.executor.hold(PathBuf::from(&record.subject));
        }
        for record in records {
            let Some(turn) = self.turn(record.id).await else {
                continue;
            };
            let observed = self
                .executor
                .observe(recorded_kind(record.kind), &record.subject)
                .await;
            let (state, content) = match observed {
                Ok(observed) => (observed.state, observed.content),
                // A service removed, a file grown past the limit: what is found is that it cannot be read.
                Err(error) => (format!("unreadable: {error}"), None),
            };
            // A content is kept only where the record's may be shown.
            let content = content.filter(|_| record.content.is_some());
            changed |= self
                .store
                .call(move |store| store.found(&record, turn, &state, content.as_deref()))
                .await?;
        }
        *lock(&self.checked) = Some(Instant::now());
        if changed {
            self.events.publish(Event::DifferencesChanged);
        }
        self.write_page().await;
        Ok(())
    }

    /// The records with a difference open: before a command, what was changed outside Kelpy until then.
    pub(in crate::agent) async fn differing(&self) -> std::collections::HashSet<i64> {
        self.store
            .call(|store| store.differences())
            .await
            .map(|differences| {
                differences
                    .iter()
                    .map(|difference| difference.record.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// After the command `command` Kelpy ran in `directory` for the action `action_id`: what it changed among
    /// Kelpy's records is Kelpy's own change, recorded as that action left it, never a change made outside Kelpy.
    ///
    /// A change found after the command is taken as its own only with evidence of it: the command names what changed
    /// where it writes it (see [`names`]). Something else may change the same things while it runs, and the timing
    /// alone does not tell who did: a change the command does not name, or names only to read it, stays a change made
    /// outside Kelpy, for the administrator to settle. The records `outside`, differing already when the command started (see [`Server::differing`]), stay
    /// as they are; a difference found since, by a check that ran meanwhile, is replaced only if the command names it.
    pub(in crate::agent) async fn absorb(
        &self,
        action_id: i64,
        outside: &std::collections::HashSet<i64>,
        command: &str,
        directory: &Path,
    ) -> Result<(), AgentError> {
        let _checking = self.checking.lock().await;
        let records = self.store.call(|store| store.records()).await?;
        let page = self
            .memory
            .join(format!("{}.md", kelpy_tools::memory::SERVER_PAGE))
            .to_string_lossy()
            .into_owned();
        let mut changed = Vec::new();
        for record in records {
            if outside.contains(&record.id)
                || record.subject == page
                || !names(command, directory, record.kind, &record.subject)
            {
                continue;
            }
            let (state, content) = match self
                .executor
                .observe(recorded_kind(record.kind), &record.subject)
                .await
            {
                Ok(observed) => (observed.state, observed.content),
                // As `check` notes it, so that the next check finds it as expected.
                Err(error) => (format!("unreadable: {error}"), None),
            };
            if state != record.expected {
                let content = content.filter(|_| record.content.is_some());
                changed.push((record, state, content));
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        self.store
            .call(move |store| {
                for (record, state, content) in &changed {
                    store.record(
                        record.kind,
                        &record.subject,
                        state,
                        content.as_deref(),
                        record.secret,
                        Some(action_id),
                    )?;
                }
                Ok(())
            })
            .await?;
        self.events.publish(Event::DifferencesChanged);
        drop(_checking);
        self.write_page().await;
        Ok(())
    }

    /// The turn of an observation of the record `id` about to start; `None` if the record is gone or the turn could
    /// not be taken: then nothing is noted of it this time.
    async fn turn(&self, id: i64) -> Option<i64> {
        self.store
            .call(move |store| store.observing(id))
            .await
            .ok()
            .flatten()
    }

    /// The differences not settled, as the administrator sees them.
    pub async fn differences(&self) -> Result<Vec<DifferenceView>, AgentError> {
        let differences = self.store.call(|store| store.differences()).await?;
        Ok(differences.iter().map(view).collect())
    }

    /// The differences for the model, if there are any.
    pub(in crate::agent) async fn notes(&self) -> Option<String> {
        let differences = self.store.call(|store| store.differences()).await.ok()?;
        if differences.is_empty() {
            return None;
        }
        let mut notes = String::from(
            "## Changes made outside Kelpy\n\nKelpy found these differences from what it last changed and checked \
             on this server. Someone or something changed them outside Kelpy: tell the administrator when it \
             matters to the request, explain what changed and what it may mean, and do not undo them unless the \
             administrator asks. The administrator settles them in the Web UI (keep the change, or revert to Kelpy's \
             version).\n",
        );
        for difference in &differences {
            let view = view(difference);
            let mut note = format!(
                "\n- {} {}: expected {}, found {}.",
                kind_word(view.kind),
                view.subject,
                short(&view.expected),
                short(&view.found)
            );
            if let Some(diff) = &view.diff {
                note.push_str(&format!(
                    "\n```diff\n{}\n```",
                    cut(diff, MAX_NOTE).trim_end()
                ));
            }
            if notes.len() + note.len() > MAX_NOTES {
                notes.push_str("\n- …and more, listed in the Web UI.");
                break;
            }
            notes.push_str(&note);
        }
        Some(notes)
    }

    /// Accepts a difference: what was found is expected from now on.
    pub async fn accept(&self, id: i64) -> Result<(), AgentError> {
        self.store
            .call(move |store| store.settle_difference(id, Settled::Accepted))
            .await?;
        self.events.publish(Event::DifferencesChanged);
        self.write_page().await;
        Ok(())
    }
}

/// The memory page `server.md`: what Kelpy changed and expects to find, by kind, and what was changed outside it.
fn page(records: &[&Record], differences: &[Difference]) -> String {
    let mut page = String::from(
        "# Server\n\nWhat Kelpy changed on this server, checked, and expects to find; and what was changed outside \
         Kelpy since. Kelpy writes this page from its records: write your own notes on other pages.\n",
    );
    for (kind, heading) in [
        (RecordKind::File, "Files"),
        (RecordKind::Service, "Services"),
        (RecordKind::Package, "Packages"),
    ] {
        let lines: Vec<String> = records
            .iter()
            .filter(|record| record.kind == kind)
            .map(|record| {
                // With the memory shared, which administrator's Kelpy made the change.
                let by = record
                    .recorded_by
                    .as_ref()
                    .map(|name| format!(", by {name}"))
                    .unwrap_or_default();
                match kind {
                    RecordKind::File => {
                        format!(
                            "- {} (since {}{by})",
                            record.subject,
                            utc(record.recorded_at)
                        )
                    }
                    _ if by.is_empty() => format!("- {}: {}", record.subject, record.expected),
                    _ => format!("- {}: {} ({})", record.subject, record.expected, &by[2..]),
                }
            })
            .collect();
        if !lines.is_empty() {
            page.push_str(&format!("\n## {heading}\n\n{}\n", lines.join("\n")));
        }
    }
    if records.is_empty() {
        page.push_str("\nKelpy has changed nothing on this server yet.\n");
    }
    if !differences.is_empty() {
        let lines: Vec<String> = differences
            .iter()
            .map(|difference| {
                format!(
                    "- {} {}: {}, found on {}",
                    kind_word(difference.record.kind),
                    difference.record.subject,
                    if difference.found.starts_with("sha256:") {
                        "changed".to_owned()
                    } else {
                        format!("now {}", difference.found)
                    },
                    utc(difference.found_at)
                )
            })
            .collect();
        page.push_str(&format!(
            "\n## Changed outside Kelpy, not settled\n\n{}\n",
            lines.join("\n")
        ));
    }
    page
}

/// A difference as the administrator sees it.
fn view(difference: &Difference) -> DifferenceView {
    let record = &difference.record;
    let diff =
        match (&record.content, &difference.content) {
            (Some(expected), Some(found)) => Some(kelpy_tools::change::diff(
                Path::new(&record.subject),
                expected,
                found,
            )),
            (Some(expected), None) if difference.found == "missing" => Some(
                kelpy_tools::change::diff(Path::new(&record.subject), expected, ""),
            ),
            _ => None,
        };
    DifferenceView {
        id: difference.id,
        kind: record.kind,
        subject: record.subject.clone(),
        expected: record.expected.clone(),
        found: difference.found.clone(),
        diff,
        found_at: difference.found_at,
        recorded_at: record.recorded_at,
        can_put_back: record.kind == RecordKind::File && record.content.is_some(),
    }
}

fn kind(kind: RecordedKind) -> RecordKind {
    match kind {
        RecordedKind::File => RecordKind::File,
        RecordedKind::Service => RecordKind::Service,
        RecordedKind::Package => RecordKind::Package,
    }
}

/// Whether the command `command`, run in `directory`, names the subject of a record where it changes it (see
/// [`kelpy_tools::written`]): the evidence that a change of it found after the command is the command's. A command
/// that only reads a file, or asks for a service's state, names nothing it changes. A file by its path, or by its path
/// from `directory` as the command's changes of folder (`cd sub`) leave it; written after a change of folder that
/// cannot be read (`cd $DIR`), by its name with its folder named too, as a whole. A service or a package by its name.
/// A file is matched as a whole argument, a name never within a longer name; on Windows without regard to case or to
/// the kind of slash. A command that changes what it does not name, such as an upgrade of every package, leaves its
/// changes to be settled as made outside Kelpy.
fn names(command: &str, directory: &Path, kind: RecordKind, subject: &str) -> bool {
    let written = kelpy_tools::written(command);
    let command = fold(command);
    match kind {
        RecordKind::File => {
            let path = Path::new(subject);
            let Some(name) = path.file_name() else {
                return false;
            };
            let name = fold(&name.to_string_lossy());
            // Each file the command writes, as written: `./site.conf` is `site.conf`.
            let files: Vec<String> = written
                .files
                .iter()
                .map(|file| {
                    let file = fold(file);
                    file.strip_prefix("./").map(str::to_owned).unwrap_or(file)
                })
                .collect();
            let writes = |file: &str| files.iter().any(|written| written == file);
            // By its path, or from the command's folder, in the forms the paths may take (Windows names a folder in
            // two forms).
            for subject in forms(path) {
                if writes(&fold(&subject.to_string_lossy())) {
                    return true;
                }
                for directory in forms(directory) {
                    if let Ok(relative) = subject.strip_prefix(&directory)
                        && writes(&fold(&relative.to_string_lossy()))
                    {
                        return true;
                    }
                }
            }
            // Written where the command went by a folder it does not say, by its name: only with its own folder
            // named, as a whole, as in `cd "$SITE" && sed -i ... nginx.conf  # /etc/nginx`. A deeper folder
            // (`/etc/nginx/sites`) is another.
            let folder = path
                .parent()
                .map(|folder| fold(&folder.to_string_lossy()))
                .unwrap_or_default();
            let elsewhere = written
                .elsewhere
                .iter()
                .any(|file| fold(file).strip_prefix("./").unwrap_or(&fold(file)) == name);
            !folder.is_empty()
                && folder != "/"
                && elsewhere
                && whole_folder(&command, folder.trim_end_matches('/'))
        }
        RecordKind::Service => {
            let services = fold(&written.services.join("\n"));
            let subject = fold(subject);
            let unit = subject.strip_suffix(".service").unwrap_or(&subject);
            word(&services, unit) || word(&services, &format!("{unit}.service"))
        }
        RecordKind::Package => word(&fold(&written.packages.join("\n")), &fold(subject)),
    }
}

/// `text` compared as the system compares names: on Windows without regard to case, with either slash.
fn fold(text: &str) -> String {
    if cfg!(windows) {
        text.replace('\\', "/").to_lowercase()
    } else {
        text.to_owned()
    }
}

/// `path` as given, and with its folder resolved where it exists: on Windows a folder has a short and a long name.
fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    let resolved = match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) if !folder.as_os_str().is_empty() => {
            std::fs::canonicalize(folder).map(|folder| folder.join(name))
        }
        _ => std::fs::canonicalize(path),
    };
    forms.extend(resolved.ok().filter(|resolved| resolved != path));
    forms
}

/// Whether `text` holds `name` as a whole: not within a longer name or path.
fn word(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let part = |c: char| c.is_alphanumeric() || "._-@+".contains(c);
    text.match_indices(name).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(part)
            && !text[at + name.len()..].chars().next().is_some_and(part)
    })
}

/// Whether `text` holds the folder `folder` as a whole: as [`word`], and not as the start of a deeper folder
/// (`/etc/nginx` is not in `cd /etc/nginx/sites`); a slash closing it (`/etc/nginx/`) is the folder itself.
fn whole_folder(text: &str, folder: &str) -> bool {
    if folder.is_empty() {
        return false;
    }
    let part = |c: char| c.is_alphanumeric() || "._-@+".contains(c);
    text.match_indices(folder).any(|(at, _)| {
        let mut after = text[at + folder.len()..].chars();
        let next = after.next();
        let deeper = next == Some('/') && after.next().is_some_and(|c| part(c) || c == '/');
        !text[..at].chars().next_back().is_some_and(part) && !next.is_some_and(part) && !deeper
    })
}

fn recorded_kind(kind: RecordKind) -> RecordedKind {
    match kind {
        RecordKind::File => RecordedKind::File,
        RecordKind::Service => RecordedKind::Service,
        RecordKind::Package => RecordedKind::Package,
    }
}

/// A digest shortened for reading; other states as they are.
fn short(state: &str) -> String {
    match state.strip_prefix("sha256:") {
        Some(hex) => format!("content {}…", &hex[..hex.len().min(12)]),
        None => state.to_owned(),
    }
}

/// `text` cut to at most `limit` bytes, where a character ends.
fn cut(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let end = (0..=limit)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0);
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_owns_a_change_only_of_what_it_names() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("site.conf");
        let subject = file.to_string_lossy().into_owned();
        let elsewhere = tempfile::tempdir().unwrap();
        let (here, there) = (folder.path(), elsewhere.path());
        let file_kind = RecordKind::File;
        // By its path, from the command's folder, or by its name with its folder named.
        let by_path = format!("sed -i s/80/81/ '{subject}'");
        assert!(names(&by_path, there, file_kind, &subject));
        assert!(names("echo x > site.conf", here, file_kind, &subject));
        assert!(names(
            "echo x > ./site.conf; cat site.conf",
            here,
            file_kind,
            &subject
        ));
        let parent = here.to_string_lossy().into_owned();
        let by_folder = format!("cd {parent} && sed -i s/a/b/ site.conf");
        assert!(names(&by_folder, there, file_kind, &subject));
        // Not by a name alone in another folder, nor within a longer name.
        assert!(!names("echo x > site.conf", there, file_kind, &subject));
        assert!(!names("echo x > site.conf.bak", here, file_kind, &subject));
        assert!(!names("echo x > mysite.conf", here, file_kind, &subject));
        assert!(!names("sleep 5", here, file_kind, &subject));
        // After a change of folder, a name is in the folder the command went to: the file of the same name where it
        // started, changed meanwhile by someone else, is not the command's.
        let sub = here.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let in_sub = sub.join("site.conf").to_string_lossy().into_owned();
        for command in [
            "cd sub && echo x > site.conf",
            "Set-Location sub; Set-Content -Path site.conf -Value x",
            "pushd sub && echo x > ./site.conf && popd",
            // Another shell, or a subshell, that goes there and writes there.
            "bash -c 'cd sub && echo x > site.conf'",
            "cmd.exe /c \"cd sub && echo x > site.conf\"",
            "(cd sub && echo x > site.conf)",
            // Down again after coming back.
            "cd sub; cd ..; cd sub; echo x > site.conf",
        ] {
            assert!(!names(command, here, file_kind, &subject), "{command}");
            assert!(names(command, here, file_kind, &in_sub), "{command}");
        }
        // Where the command went back to, or never left: another shell's `cd` moves only that shell.
        for command in [
            "cd sub && cd .. && echo x > site.conf",
            "cmd.exe /c cd sub; echo x > site.conf",
            "(cd sub && make) ; echo x > site.conf",
            "Push-Location sub; Pop-Location; Set-Content -Path site.conf -Value x",
            "pwsh -Command \"Push-Location sub; Pop-Location; Set-Content -Path site.conf -Value x\"",
        ] {
            assert!(names(command, here, file_kind, &subject), "{command}");
            assert!(!names(command, here, file_kind, &in_sub), "{command}");
        }
        // A deeper folder named is not the file's own; a folder that cannot be read names nothing.
        let deeper = format!(
            "cd {parent}{}sub && echo x > site.conf",
            std::path::MAIN_SEPARATOR
        );
        assert!(!names(&deeper, there, file_kind, &subject));
        assert!(!names(
            "cd \"$SITE\" && echo x > site.conf",
            here,
            file_kind,
            &subject
        ));
        // Nor where it only reads it.
        assert!(!names("cat site.conf", here, file_kind, &subject));
        assert!(!names(
            &format!("cat '{subject}'"),
            there,
            file_kind,
            &subject
        ));
        assert!(!names(
            "cp site.conf /tmp/backup.conf",
            here,
            file_kind,
            &subject
        ));
        // Its name written as a value into another file.
        for value in [
            "Set-Content -Path other.conf -Value site.conf",
            "Set-Content other.conf site.conf",
            "tar czf backup.tgz site.conf",
        ] {
            assert!(!names(value, here, file_kind, &subject), "{value}");
        }
        // Services by their unit, packages by their name.
        let service = RecordKind::Service;
        assert!(names(
            "systemctl restart nginx",
            here,
            service,
            "nginx.service"
        ));
        assert!(names(
            "systemctl restart nginx.service",
            here,
            service,
            "nginx"
        ));
        assert!(!names("nginx -t", here, service, "php8.1-fpm"));
        assert!(!names("systemctl status nginx", here, service, "nginx"));
        assert!(names("apt-get install -y nginx", here, service, "nginx"));
        assert!(!names(
            "systemctl restart php8.1-fpm-old",
            here,
            service,
            "php8.1-fpm"
        ));
        let package = RecordKind::Package;
        assert!(names("apt-get install -y curl", here, package, "curl"));
        assert!(!names("apt-get upgrade -y", here, package, "curl"));
        assert!(!names("apt-cache policy curl", here, package, "curl"));
        assert!(!names("apt-get install -y libcurl4", here, package, "curl"));
    }

    #[test]
    fn the_server_page_says_whose_kelpy_made_each_change_when_known() {
        let record = |id, kind, subject: &str, expected: &str, by: Option<&str>| Record {
            id,
            kind,
            subject: subject.into(),
            expected: expected.into(),
            content: None,
            action_id: None,
            recorded_at: 0,
            secret: false,
            recorded_by: by.map(Into::into),
        };
        let file = record(
            1,
            RecordKind::File,
            "/etc/nginx/nginx.conf",
            "sha256:a",
            Some("alice"),
        );
        let service = record(
            2,
            RecordKind::Service,
            "nginx",
            "active, enabled",
            Some("bob"),
        );
        let package = record(3, RecordKind::Package, "curl", "8.5.0", None);
        let text = page(&[&file, &service, &package], &[]);
        assert!(text.contains("- /etc/nginx/nginx.conf (since "), "{text}");
        assert!(text.contains(", by alice)"), "{text}");
        assert!(text.contains("- nginx: active, enabled (by bob)"), "{text}");
        assert!(text.contains("- curl: 8.5.0\n"), "{text}");
    }

    #[tokio::test]
    async fn a_page_waiting_for_another_kelpy_is_written_from_the_records_as_they_are_then() {
        use crate::agent::{Agent, Endpoints};
        use crate::home::Home;
        use kelpy_storage::Store;
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let memory = dir.path().join("memory");
        fs::create_dir(&memory).unwrap();
        let home = Home::init(dir.path().join("home"))
            .unwrap()
            .with_memory(memory.clone());
        let path = memory.join("server.md");
        let subject = path.to_string_lossy().into_owned();
        let shared = dir.path().join("server.db");
        let mut store = Store::in_memory().unwrap();
        store.share_records(&shared).unwrap();
        let mut other = Store::in_memory().unwrap();
        other.share_records(&shared).unwrap();
        other.set_recorder("other-admin");
        let agent = Agent::new(&home, store, None, Endpoints::default()).unwrap();

        // Another Kelpy is writing the memory: this one's page waits for it.
        let held = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(memory.join(".kelpy-writing"))
            .unwrap();
        held.lock().unwrap();
        let server = std::sync::Arc::clone(&agent.server);
        let waiting = tokio::spawn(async move { server.write_page().await });
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Meanwhile the other records a change and writes the page with it.
        other
            .record(
                RecordKind::Service,
                "nginx",
                "active, enabled",
                None,
                false,
                None,
            )
            .unwrap();
        let records = other.records().unwrap();
        let newer = page(&records.iter().collect::<Vec<_>>(), &[]);
        fs::write(&path, &newer).unwrap();
        other
            .record(
                RecordKind::File,
                &subject,
                &kelpy_tools::change::digest(&newer),
                Some(&newer),
                false,
                None,
            )
            .unwrap();
        drop(held);

        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.contains("- nginx: active, enabled"), "{written}");
        assert!(other.differences().unwrap().is_empty());
    }
}
