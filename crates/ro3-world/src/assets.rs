//! Client asset categories (`PBAsset_Type`) and the datasets that materialize them.

pub const ASSET_DATASETS: &[(i64, &[u32])] = &[
    (0, &[5021]),
    (1, &[5066]),
    (3, &[5056]),
    (4, &[5012]),
    (5, &[5025]),
    (6, &[5009]),
    (7, &[5026]),
    (8, &[5007]),
    (9, &[5047]),
    (10, &[5031]),
    (11, &[5035]),
    (12, &[5059]),
    (14, &[5061]),
    (15, &[5019]),
    (17, &[5065]),
    (18, &[5004]),
    (19, &[5009, 5026, 5057]),
    (20, &[5040]),
    (21, &[5017]),
    (22, &[5011]),
    (23, &[5027]),
    (26, &[5034]),
    (27, &[5058]),
    (30, &[5060]),
    (31, &[5067]),
    (35, &[5024]),
    (36, &[5032]),
    (37, &[5057]),
    (38, &[5005]),
    (39, &[5062]),
    (40, &[5016]),
    (41, &[5043]),
    (43, &[5006, 5041]),
    (44, &[5003]),
    (46, &[5008]),
    (47, &[5022]),
    (48, &[5013]),
    (51, &[5015]),
    (52, &[5033]),
    (54, &[5023]),
    (55, &[5018]),
    (56, &[5020]),
    (57, &[5064]),
    (58, &[5063]),
    (59, &[5010]),
    (60, &[5001]),
    (63, &[5002]),
    (64, &[5038]),
    (65, &[5039]),
    (66, &[5042]),
    (68, &[5044]),
    (69, &[5045]),
    (71, &[5046]),
    (72, &[5049]),
    (73, &[5050]),
    (75, &[5052]),
    (76, &[5053]),
    (78, &[5055]),
    (79, &[5068]),
    (81, &[5069]),
    (82, &[5070]),
    (84, &[5071]),
];

pub fn datasets(asset_type: i64) -> &'static [u32] {
    ASSET_DATASETS
        .iter()
        .find(|(kind, _)| *kind == asset_type)
        .map(|(_, ids)| *ids)
        .unwrap_or(&[])
}

pub fn requested(requested: &[i64]) -> Vec<i64> {
    if requested.is_empty() {
        return ASSET_DATASETS.iter().map(|(kind, _)| *kind).collect();
    }
    let mut seen = std::collections::HashSet::new();
    requested
        .iter()
        .copied()
        .filter(|kind| seen.insert(*kind))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_categories_to_datasets_and_deduplicates_requests() {
        assert_eq!(datasets(5), &[5025]);
        assert_eq!(datasets(19), &[5009, 5026, 5057]);
        assert!(datasets(999).is_empty());
        assert_eq!(requested(&[5, 5, 6]), vec![5, 6]);
        assert_eq!(requested(&[]).len(), ASSET_DATASETS.len());
    }
}
