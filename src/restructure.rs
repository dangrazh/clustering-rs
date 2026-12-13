//! Changes people make to an analysis's clusters by hand: merging whole clusters into a new
//! one, or making a new cluster of chosen records. Either way the result is one new cluster
//! with a new ID, and clusters left empty are removed.
//!
//! Review data follows the records: a theme keeps its status, reviewer, comments and
//! renamed title when it moves to the new cluster. The new cluster starts at Review with no
//! reviewer, and takes over the cluster-level comments of the clusters it replaces; their
//! cluster-level status and reviewer are dropped.
use crate::clustering::themes_of;
use crate::labels::{short_descriptions, LabelStyle, Labeler};
use crate::model::{AnalysisRun, Cluster, ClusterId, RowIndex};
use crate::storage::Reviewer;
use crate::workflow::{validate_label, Annotation, Annotations, Workflow};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Change {
    /// `others` join `target`; all of them are replaced by the new cluster.
    Merge { target: usize, others: Vec<usize>, label: String },
    /// The records (source rows) leave their clusters, themes or Unclustered for a new cluster.
    Create { rows: Vec<RowIndex>, label: String },
}

/// What happened to each review entity (`"3"` for a cluster, `"3:2"` for a theme).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub cluster: ClusterId,
    /// Entities that keep their review data under a new key.
    pub moved: Vec<(String, String)>,
    /// Removed clusters whose cluster-level comments move to the new cluster.
    pub comments_from: Vec<String>,
    /// Entities removed with their review data (apart from comments moved above).
    pub removed: Vec<String>,
    /// New entities: the cluster first, then its themes.
    pub added: Vec<String>,
}

impl Plan {
    pub fn cluster_key(&self) -> String {
        self.cluster.0.to_string()
    }
}

/// The analysis after `change`, and what happened to its review entities.
pub fn restructure(run: &AnalysisRun, change: &Change, style: LabelStyle) -> Result<(AnalysisRun, Plan)> {
    let mut run = run.clone();
    let id = ClusterId(run.clusters.iter().map(|c| c.id.0).max().unwrap_or(0) + 1);
    let mut plan = Plan { cluster: id, moved: vec![], comments_from: vec![], removed: vec![], added: vec![] };
    match change {
        Change::Merge { target, others, label } => {
            validate_label(label)?;
            let label = label.trim().to_owned();
            ensure!(!others.is_empty(), "Select at least one other cluster to merge.");
            let mut order = vec![*target];
            for other in others {
                ensure!(!order.contains(other), "A cluster can be merged only once.");
                order.push(*other);
            }
            ensure!(!order.contains(&ClusterId::UNCLUSTERED.0), "Unclustered incidents cannot be merged.");
            let mut parts = Vec::with_capacity(order.len());
            for cluster in &order {
                let position = run
                    .clusters
                    .iter()
                    .position(|c| c.id.0 == *cluster)
                    .with_context(|| format!("Cluster {cluster} no longer exists. Reload the analysis."))?;
                parts.push(position);
            }
            let at = parts[0];
            let mut merged = Cluster { id, label, incident_row_indices: Vec::new(), subgroups: Vec::new() };
            for position in &parts {
                let old = &run.clusters[*position];
                merged.incident_row_indices.extend_from_slice(&old.incident_row_indices);
                for theme in &old.subgroups {
                    let mut theme = theme.clone();
                    let from = format!("{}:{}", old.id.0, theme.id);
                    theme.id = merged.subgroups.len() + 1;
                    plan.moved.push((from, format!("{}:{}", id.0, theme.id)));
                    merged.subgroups.push(theme);
                }
                plan.comments_from.push(old.id.0.to_string());
                plan.removed.push(old.id.0.to_string());
            }
            merged.incident_row_indices.sort_unstable();
            plan.added.push(id.0.to_string());
            // The new cluster takes the place of the one the merge was started from.
            run.clusters[at] = merged;
            let gone = parts[1..].iter().copied().collect::<HashSet<_>>();
            let mut position = 0;
            run.clusters.retain(|_| {
                position += 1;
                !gone.contains(&(position - 1))
            });
        }
        Change::Create { rows, label } => {
            validate_label(label)?;
            let label = label.trim().to_owned();
            let chosen = rows.iter().copied().collect::<BTreeSet<_>>();
            ensure!(!chosen.is_empty(), "No records are shown to put in a new cluster.");
            let processed = run.processed_incidents.iter().map(|r| r.source_row_index).collect::<HashSet<_>>();
            ensure!(chosen.iter().all(|row| processed.contains(row)), "Only analysed records can form a cluster.");
            for cluster in &mut run.clusters {
                cluster.incident_row_indices.retain(|row| !chosen.contains(row));
                let key = cluster.id.0;
                cluster.subgroups.retain_mut(|theme| {
                    theme.incident_row_indices.retain(|row| !chosen.contains(row));
                    let keep = !theme.incident_row_indices.is_empty();
                    if !keep {
                        plan.removed.push(format!("{key}:{}", theme.id));
                    }
                    keep
                });
            }
            run.unclustered_row_indices.retain(|row| !chosen.contains(row));
            // Clusters left without records disappear; Unclustered always stays.
            run.clusters.retain(|cluster| {
                let keep = cluster.id == ClusterId::UNCLUSTERED || !cluster.incident_row_indices.is_empty();
                if !keep {
                    plan.comments_from.push(cluster.id.0.to_string());
                    plan.removed.push(cluster.id.0.to_string());
                }
                keep
            });
            let rows = chosen.into_iter().collect::<Vec<_>>();
            let titles = short_descriptions(&run.source, &run.mapping, &run.processed_incidents);
            let labeler = Labeler::new(&run.processed_incidents, titles, &run.settings.label_terms, style);
            let subgroups = themes_of(&run.processed_incidents, &rows, id, &run.settings, &labeler);
            drop(labeler);
            plan.added.push(id.0.to_string());
            plan.added.extend(subgroups.iter().map(|theme| format!("{}:{}", id.0, theme.id)));
            let cluster = Cluster { id, label, incident_row_indices: rows, subgroups };
            let at = run.clusters.iter().position(|c| c.id == ClusterId::UNCLUSTERED).unwrap_or(run.clusters.len());
            run.clusters.insert(at, cluster);
        }
    }
    if let Some(unclustered) = run.clusters.iter_mut().find(|c| c.id == ClusterId::UNCLUSTERED) {
        unclustered.incident_row_indices = run.unclustered_row_indices.clone();
    }
    crate::session::validate_run(&run)?;
    Ok((run, plan))
}

/// The review data of the restructured analysis. The revision moves on, so edits made
/// against the old clusters are refused.
pub fn apply_to_annotations(annotations: &Annotations, plan: &Plan) -> Annotations {
    let mut next = annotations.clone();
    next.revision += 1;
    for (from, to) in &plan.moved {
        if let Some(mut entry) = next.entries.remove(from) {
            for event in &mut entry.history {
                event.target = to.clone();
            }
            next.entries.insert(to.clone(), entry);
        }
        if let Some(label) = next.labels.remove(from) {
            next.labels.insert(to.clone(), label);
        }
    }
    let mut comments = Vec::new();
    for key in &plan.comments_from {
        if let Some(entry) = next.entries.get_mut(key) {
            comments.append(&mut entry.comments);
        }
    }
    for key in &plan.removed {
        next.entries.remove(key);
        next.labels.remove(key);
    }
    for key in &plan.added {
        let workflow = (!key.contains(':')).then(Workflow::default);
        next.entries.insert(key.clone(), Annotation { workflow, ..Default::default() });
    }
    if let Some(entry) = next.entries.get_mut(&plan.cluster_key()) {
        comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        entry.comments = comments;
    }
    next
}

/// Reviewers by entity after the change: moved themes keep theirs, removed entities lose theirs.
pub fn apply_to_reviewers(reviewers: &BTreeMap<String, Reviewer>, plan: &Plan) -> BTreeMap<String, Reviewer> {
    let mut next = reviewers.clone();
    for (from, to) in &plan.moved {
        if let Some(reviewer) = next.remove(from) {
            next.insert(to.clone(), reviewer);
        }
    }
    for key in &plan.removed {
        next.remove(key);
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ColumnMapping, IncidentRecord, RunSettings, SourceTable, Subgroup, TimingMetrics};
    use crate::workflow::{Actor, Comment};

    fn record(row: usize, text: &str) -> IncidentRecord {
        IncidentRecord {
            source_row_index: row,
            incident_number: format!("INC{row}"),
            analysis_text: text.into(),
            filter_values: Default::default(),
            parsed_date: None,
        }
    }

    fn cluster(id: usize, themes: &[&[usize]]) -> Cluster {
        let mut rows = themes.iter().flat_map(|t| t.iter().copied()).collect::<Vec<_>>();
        rows.sort_unstable();
        Cluster {
            id: ClusterId(id),
            label: format!("Cluster {id}"),
            incident_row_indices: rows,
            subgroups: themes
                .iter()
                .enumerate()
                .map(|(i, rows)| Subgroup { id: i + 1, label: format!("Theme {id}.{}", i + 1), incident_row_indices: rows.to_vec() })
                .collect(),
        }
    }

    /// Rows 0–9: cluster 1 (themes 0–2, 3–4), cluster 2 (5–6), cluster 3 (7), unclustered 8–9.
    fn analysis() -> AnalysisRun {
        let rows = (0..10).map(|i| vec![format!("INC{i}"), format!("printer jam on floor {}", i % 3)]).collect::<Vec<_>>();
        let source = SourceTable { source_path: None, worksheet_name: None, headers: vec!["Number".into(), "Short Description".into()], rows };
        let mapping = ColumnMapping { incident_number: Some(0), short_description: Some(1), ..Default::default() };
        AnalysisRun {
            column_types: vec![],
            processed_incidents: (0..10).map(|i| record(i, &source.rows[i][1])).collect(),
            source,
            mapping,
            settings: RunSettings {
                minimum_cluster_size: 2,
                similarity_threshold_percent: 42,
                subgroup_similarity_threshold_percent: 58,
                label_terms: Default::default(),
            },
            ignored_rows: vec![],
            clusters: vec![cluster(1, &[&[0, 1, 2], &[3, 4]]), cluster(2, &[&[5, 6]]), cluster(3, &[&[7]])],
            unclustered_row_indices: vec![8, 9],
            timings: TimingMetrics::default(),
        }
        .with_unclustered()
    }

    fn comment(id: &str) -> Comment {
        Comment {
            id: id.into(),
            text: "note".into(),
            author: Actor { name: "Ann".into(), email: "ann@example.invalid".into() },
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: None,
        }
    }

    #[test]
    fn merging_moves_themes_with_their_review_data_into_a_new_cluster() {
        let run = analysis();
        let change = Change::Merge { target: 2, others: vec![1], label: " Printers ".into() };
        let (next, plan) = restructure(&run, &change, LabelStyle::default()).unwrap();
        let ids = next.clusters.iter().map(|c| c.id.0).collect::<Vec<_>>();
        assert_eq!(ids, vec![4, 3, 0], "the new cluster takes the merge target's place");
        let merged = &next.clusters[0];
        assert_eq!(merged.label, "Printers");
        assert_eq!(merged.incident_row_indices, vec![0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(merged.subgroups.iter().map(|t| (t.id, t.incident_row_indices.clone())).collect::<Vec<_>>(), vec![(1, vec![5, 6]), (2, vec![0, 1, 2]), (3, vec![3, 4])]);
        assert_eq!(plan.moved, vec![("2:1".into(), "4:1".into()), ("1:1".into(), "4:2".into()), ("1:2".into(), "4:3".into())]);
        assert_eq!(plan.removed, vec!["2".to_owned(), "1".to_owned()]);
        assert_eq!(plan.added, vec!["4".to_owned()]);

        let mut annotations = Annotations::new(&run);
        annotations.entries.get_mut("1").unwrap().comments.push(comment("c1"));
        annotations.entries.get_mut("1:2").unwrap().comments.push(comment("c2"));
        annotations.entries.get_mut("1:2").unwrap().workflow = Some(Workflow::default());
        annotations.labels.insert("1:2".into(), "Renamed".into());
        annotations.labels.insert("1".into(), "Old name".into());
        let next_annotations = apply_to_annotations(&annotations, &plan);
        next_annotations.validate(&next).unwrap();
        assert_eq!(next_annotations.revision, annotations.revision + 1);
        assert_eq!(next_annotations.entries["4"].comments, vec![comment("c1")]);
        assert_eq!(next_annotations.entries["4:3"].comments, vec![comment("c2")]);
        assert!(next_annotations.entries["4:3"].workflow.is_some());
        assert_eq!(next_annotations.labels, BTreeMap::from([("4:3".to_owned(), "Renamed".to_owned())]));

        let reviewers = BTreeMap::from([("1".to_owned(), Reviewer::default()), ("1:2".to_owned(), Reviewer { unconfirmed: true, ..Default::default() })]);
        let next_reviewers = apply_to_reviewers(&reviewers, &plan);
        assert_eq!(next_reviewers.keys().collect::<Vec<_>>(), vec!["4:3"]);
    }

    #[test]
    fn merging_refuses_unclustered_unknown_and_repeated_clusters() {
        let run = analysis();
        let merge = |target, others: Vec<usize>| restructure(&run, &Change::Merge { target, others, label: "x".into() }, LabelStyle::default());
        assert!(merge(1, vec![0]).is_err());
        assert!(merge(1, vec![9]).is_err());
        assert!(merge(1, vec![2, 2]).is_err());
        assert!(merge(1, vec![]).is_err());
        assert!(restructure(&run, &Change::Merge { target: 1, others: vec![2], label: "  ".into() }, LabelStyle::default()).is_err());
    }

    #[test]
    fn a_created_cluster_takes_its_records_from_clusters_themes_and_unclustered() {
        let run = analysis();
        // Theme 1:2 and cluster 3 are emptied; cluster 2 keeps row 6; row 9 stays unclustered.
        let change = Change::Create { rows: vec![3, 4, 5, 7, 8], label: "Picked".into() };
        let (next, plan) = restructure(&run, &change, LabelStyle::default()).unwrap();
        let ids = next.clusters.iter().map(|c| c.id.0).collect::<Vec<_>>();
        assert_eq!(ids, vec![1, 2, 4, 0]);
        assert_eq!(next.clusters[0].subgroups.len(), 1);
        assert_eq!(next.clusters[1].incident_row_indices, vec![6]);
        let created = &next.clusters[2];
        assert_eq!(created.incident_row_indices, vec![3, 4, 5, 7, 8]);
        let themed = created.subgroups.iter().flat_map(|t| t.incident_row_indices.iter().copied()).collect::<BTreeSet<_>>();
        assert_eq!(themed, BTreeSet::from([3, 4, 5, 7, 8]), "every record of the new cluster is in a theme");
        assert_eq!(next.unclustered_row_indices, vec![9]);
        assert_eq!(next.clusters[3].incident_row_indices, vec![9]);
        assert_eq!(plan.removed, vec!["1:2".to_owned(), "3:1".to_owned(), "3".to_owned()]);
        assert_eq!(plan.comments_from, vec!["3".to_owned()]);
        assert_eq!(plan.added[0], "4");
        assert_eq!(plan.added.len(), 1 + created.subgroups.len());

        let mut annotations = Annotations::new(&run);
        annotations.entries.get_mut("3").unwrap().comments.push(comment("c3"));
        let next_annotations = apply_to_annotations(&annotations, &plan);
        next_annotations.validate(&next).unwrap();
        assert_eq!(next_annotations.entries["4"].comments, vec![comment("c3")]);
    }

    #[test]
    fn a_created_cluster_needs_analysed_records() {
        let run = analysis();
        let create = |rows: Vec<usize>| restructure(&run, &Change::Create { rows, label: "x".into() }, LabelStyle::default());
        assert!(create(vec![]).is_err());
        assert!(create(vec![42]).is_err());
    }

    /// Timing on a large session: `RESTRUCTURE_SESSION=target/benchmark-200000.icas cargo test --release -- --ignored creating_a_cluster_in_a_large`.
    #[test]
    #[ignore]
    fn creating_a_cluster_in_a_large_analysis() {
        let path = std::env::var("RESTRUCTURE_SESSION").expect("RESTRUCTURE_SESSION");
        let loaded = crate::session::decode_session(&std::fs::read(path).unwrap()).unwrap();
        let rows = loaded.run.clusters.iter().filter(|c| c.id.0 != 0).take(3).flat_map(|c| c.incident_row_indices.iter().copied()).collect::<Vec<_>>();
        let started = std::time::Instant::now();
        let (next, plan) = restructure(&loaded.run, &Change::Create { rows: rows.clone(), label: "Picked".into() }, LabelStyle::default()).unwrap();
        eprintln!("create from {} records of {}: {:?}, {} themes", rows.len(), loaded.run.processed_incidents.len(), started.elapsed(), plan.added.len() - 1);
        let started = std::time::Instant::now();
        let ids = next.clusters.iter().map(|c| c.id.0).filter(|id| *id != 0).take(3).collect::<Vec<_>>();
        restructure(&next, &Change::Merge { target: ids[0], others: ids[1..].to_vec(), label: "Merged".into() }, LabelStyle::default()).unwrap();
        eprintln!("merge: {:?}", started.elapsed());
    }
}
