//! Projects: the tree the panel shows, and the project of a directory.

use std::collections::BTreeMap;
use std::path::Path;

use crate::model::{Status, TaskItem};

/// The file that names a directory's project: its first non-empty line.
pub const PROJECT_FILE: &str = ".taskproject";

/// A project and its sub-projects. Counts include the sub-projects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectNode {
    /// The last part: `ui` in `lohtty.ui`.
    pub name: String,
    /// The whole name: `lohtty.ui`.
    pub path: String,
    /// Pending tasks, waiting ones included.
    pub pending: usize,
    pub completed: usize,
    /// Sorted by name.
    pub children: Vec<ProjectNode>,
}

/// The projects of `tasks`, as a sorted forest. Deleted tasks don't count.
pub fn project_tree(tasks: &[TaskItem]) -> Vec<ProjectNode> {
    #[derive(Default)]
    struct Building {
        pending: usize,
        completed: usize,
        children: BTreeMap<String, Building>,
    }
    fn finish(name: String, parent: &str, b: Building) -> ProjectNode {
        let path = if parent.is_empty() {
            name.clone()
        } else {
            format!("{parent}.{name}")
        };
        let children = b
            .children
            .into_iter()
            .map(|(n, c)| finish(n, &path, c))
            .collect();
        ProjectNode {
            name,
            path,
            pending: b.pending,
            completed: b.completed,
            children,
        }
    }

    let mut roots: BTreeMap<String, Building> = BTreeMap::new();
    for task in tasks {
        let (pending, completed) = match task.status {
            Status::Pending => (1, 0),
            Status::Completed => (0, 1),
            _ => continue,
        };
        let Some(project) = &task.project else {
            continue;
        };
        let mut level = &mut roots;
        for part in project.split('.').filter(|p| !p.is_empty()) {
            let node = level.entry(part.to_owned()).or_default();
            node.pending += pending;
            node.completed += completed;
            level = &mut node.children;
        }
    }
    roots.into_iter().map(|(n, b)| finish(n, "", b)).collect()
}

/// The project for a directory: from the nearest `.taskproject` file, or
/// else the name of the git repository it's in. The nearer one wins.
pub fn project_for_dir(dir: &Path) -> Option<String> {
    for d in dir.ancestors() {
        if let Ok(text) = std::fs::read_to_string(d.join(PROJECT_FILE))
            && let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty())
        {
            return Some(line.to_owned());
        }
        if d.join(".git").exists() {
            return d.file_name().map(|n| n.to_string_lossy().into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::task;

    #[test]
    fn tree() {
        let mut tasks = Vec::new();
        for (project, status) in [
            ("lohtty.ui", Status::Pending),
            ("lohtty.ui", Status::Completed),
            ("lohtty.term", Status::Pending),
            ("lohtty", Status::Pending),
            ("home", Status::Deleted),
            ("home", Status::Completed),
        ] {
            let mut t = task("x");
            t.project = Some(project.to_owned());
            t.status = status;
            tasks.push(t);
        }
        tasks.push(task("no project"));

        let tree = project_tree(&tasks);
        let names: Vec<_> = tree.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(names, ["home", "lohtty"]);
        assert_eq!((tree[0].pending, tree[0].completed), (0, 1));
        let lohtty = &tree[1];
        assert_eq!((lohtty.pending, lohtty.completed), (3, 1));
        let kids: Vec<_> = lohtty.children.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(kids, ["lohtty.term", "lohtty.ui"]);
        assert_eq!(lohtty.children[1].name, "ui");
        assert_eq!(
            (lohtty.children[1].pending, lohtty.children[1].completed),
            (1, 1)
        );
    }

    #[test]
    fn dir_project() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("myrepo");
        let deep = repo.join("src/deep");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        assert_eq!(project_for_dir(&deep).as_deref(), Some("myrepo"));

        std::fs::write(repo.join("src").join(PROJECT_FILE), "\n  work.app \n").unwrap();
        assert_eq!(project_for_dir(&deep).as_deref(), Some("work.app"));
        assert_eq!(project_for_dir(&repo).as_deref(), Some("myrepo"));
        assert_eq!(project_for_dir(root.path()), None);
    }
}
