use std::collections::HashSet;
use std::sync::Arc;

use furphy_lib::engine::flavours::get_flavour_mapping;
use furphy_lib::engine::select::{select_cf_file, select_wago_release};
use furphy_lib::engine::tukui::{tukui_supports, version_prefix_for};
use furphy_lib::net::catalogue::load_or_refresh_catalogue;
use furphy_lib::net::curseforge::{create_cf_client, get_cf_files};
use furphy_lib::net::github::{create_github_client, get_github_latest_release};
use furphy_lib::net::policy::NetworkPolicy;
use furphy_lib::net::tukui::{create_tukui_client, get_tukui_addons};
use furphy_lib::net::wago::{
    create_wago_client, fetch_wago_addon_details, get_wago_releases_page,
    resolve_wago_slug_by_id, search_wago_addons, WagoSession,
};
use furphy_lib::system::game::TEST_ENV_LOCK;

struct LiveBaseUrlReset {
    vars: Vec<(&'static str, Option<String>)>,
}

impl LiveBaseUrlReset {
    fn clear_overrides() -> Self {
        let keys = [
            "FURPHY_TEST_WAGO_BASEURL",
            "FURPHY_TEST_CF_BASEURL",
            "FURPHY_TEST_GITHUB_BASEURL",
            "FURPHY_TEST_CF_CATALOGUE_BASEURL",
            "FURPHY_TEST_TUKUI_BASEURL",
        ];
        let mut vars = Vec::new();
        for k in keys {
            vars.push((k, std::env::var(k).ok()));
            std::env::remove_var(k);
        }
        Self { vars }
    }
}

impl Drop for LiveBaseUrlReset {
    fn drop(&mut self) {
        for (k, orig) in &self.vars {
            if let Some(val) = orig {
                std::env::set_var(k, val);
            } else {
                std::env::remove_var(k);
            }
        }
    }
}

/// Real API test suite hitting live upstream Wago search, category, sort, and pagination.
/// Run with: cargo test --test live_api_tests -- --ignored --nocapture
#[tokio::test]
#[ignore]
async fn live_api_wago_search_matrix_and_isolation() {
    let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = LiveBaseUrlReset::clear_overrides();

    let policy = Arc::new(NetworkPolicy::new());
    let client = create_wago_client().expect("create_wago_client");
    let session = WagoSession::new();

    // 1. Query with spaces ("Boss Mods") + retail
    let (space_items, space_total, _) = search_wago_addons(
        &policy,
        &client,
        &session,
        "retail",
        Some("Boss Mods"),
        None,
        Some("popular"),
        1,
    )
    .await
    .expect("search with spaces must pass echo check");
    assert!(space_total > 0 && !space_items.is_empty(), "Boss Mods should return results");

    // 2. Category filter ("18" = Action Bars) on forever must pass integer category echo
    let (cat_items, cat_total, cat_more) = search_wago_addons(
        &policy,
        &client,
        &session,
        "forever",
        None,
        Some("18"),
        None,
        1,
    )
    .await
    .expect("forever category=18 search must succeed");
    assert!(cat_total > 0 && cat_total < 1000, "Category 18 should narrow total: {}", cat_total);
    assert!(!cat_items.is_empty());
    assert!(cat_more);

    // 3. Name sort + search on retail
    let (named_items, _, _) = search_wago_addons(
        &policy,
        &client,
        &session,
        "retail",
        Some("details"),
        None,
        Some("name"),
        1,
    )
    .await
    .expect("sort=name with search must succeed");
    assert!(!named_items.is_empty());

    // 4. Updated sort (client-side) + search
    let (updated_items, _, _) = search_wago_addons(
        &policy,
        &client,
        &session,
        "retail",
        Some("details"),
        None,
        Some("updated"),
        1,
    )
    .await
    .expect("sort=updated must succeed without dropping search");
    assert!(!updated_items.is_empty());

    // 5. No-match query returns empty cleanly without error
    let (empty_items, empty_total, empty_more) = search_wago_addons(
        &policy,
        &client,
        &session,
        "forever",
        Some("zzzznoresults999furphy"),
        None,
        None,
        1,
    )
    .await
    .expect("no-match search must not error");
    assert!(empty_items.is_empty());
    assert_eq!(empty_total, 0);
    assert!(!empty_more);

    // 6. Forever vs Classic Era isolation: Forever must NOT return Classic-only tacotip
    let (classic_gs, _, _) = search_wago_addons(
        &policy,
        &client,
        &session,
        "classic_era",
        Some("gearscore"),
        None,
        None,
        1,
    )
    .await
    .expect("classic_era gearscore search must succeed");
    assert!(
        classic_gs.iter().any(|i| i.slug == "tacotip"),
        "classic_era search should find tacotip"
    );

    let (forever_gs, _, _) = search_wago_addons(
        &policy,
        &client,
        &session,
        "forever",
        Some("gearscore"),
        None,
        None,
        1,
    )
    .await
    .expect("forever gearscore search must succeed");
    assert!(
        !forever_gs.iter().any(|i| i.slug == "tacotip"),
        "forever search must not return Classic-only tacotip"
    );

    // 7. Pagination uniqueness across page 1 & page 2 for retail default browse
    let (p1, _, more1) = search_wago_addons(&policy, &client, &session, "retail", None, None, None, 1)
        .await
        .expect("retail page 1");
    let (p2, _, _) = search_wago_addons(&policy, &client, &session, "retail", None, None, None, 2)
        .await
        .expect("retail page 2");
    assert!(more1);
    let set1: HashSet<_> = p1.iter().map(|i| i.slug.clone()).collect();
    let set2: HashSet<_> = p2.iter().map(|i| i.slug.clone()).collect();
    assert!(set1.len() >= 10 && set2.len() >= 10);
    assert!(set1.intersection(&set2).count() <= 2, "Pages 1 and 2 must advance");
}

/// Real API test hitting Wago addon details, release selection (Retail vs Forever), and Wago ID resolution.
#[tokio::test]
#[ignore]
async fn live_api_wago_details_releases_and_id_resolution() {
    let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = LiveBaseUrlReset::clear_overrides();

    let policy = Arc::new(NetworkPolicy::new());
    let client = create_wago_client().expect("create_wago_client");
    let session = WagoSession::new();

    // 1. Addon details
    let details = fetch_wago_addon_details(&policy, &client, &session, "details-damage-meter-standalone")
        .await
        .expect("fetch_wago_addon_details must succeed");
    assert!(details.get("addon").and_then(|v| v.as_object()).is_some(), "addon details must populate");

    // 2. Release selection for Pawn (Retail vs Classic vs Forever)
    let (pawn_releases, _) = get_wago_releases_page(&policy, &client, &session, "pawn", 1)
        .await
        .expect("pawn releases must succeed");
    assert!(!pawn_releases.is_empty());

    let forever_map = get_flavour_mapping("forever", Some(16001));
    let forever_rel = select_wago_release(&pawn_releases, 1, forever_map.wago_field.as_deref().unwrap())
        .expect("pawn must resolve a WoW Forever release");
    assert!(
        forever_rel.supported_forever_patches.as_ref().map(|p| !p.is_empty()).unwrap_or(false),
        "Pawn Forever selection must pick a supported_forever_patches release, got: {:?}",
        forever_rel
    );

    let retail_map = get_flavour_mapping("retail", Some(120105));
    let retail_rel = select_wago_release(&pawn_releases, 1, retail_map.wago_field.as_deref().unwrap())
        .expect("pawn must resolve a Retail release");
    assert!(
        retail_rel.supported_retail_patches.as_ref().map(|p| !p.is_empty()).unwrap_or(false),
        "Pawn Retail selection must pick a supported_retail_patches release"
    );
    assert_ne!(forever_rel.id, retail_rel.id, "Forever and Retail releases must remain isolated");

    // 3. Opaque X-Wago-ID resolution (5NRegwG3 -> BigWigs or canonical slug)
    let resolved = resolve_wago_slug_by_id(&policy, &client, &session, "5NRegwG3")
        .await
        .expect("resolve_wago_slug_by_id must succeed");
    assert!(resolved.is_some(), "Known Wago ID 5NRegwG3 should resolve to canonical slug");
}

/// Real API test hitting Tukui, GitHub, Instawow Catalogue, and CurseForge endpoints.
#[tokio::test]
#[ignore]
async fn live_api_tukui_github_catalogue_and_curseforge() {
    let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = LiveBaseUrlReset::clear_overrides();

    let policy = Arc::new(NetworkPolicy::new());

    // 1. Tukui live API
    let tukui_client = create_tukui_client().expect("create_tukui_client");
    let tukui_addons = get_tukui_addons(&policy, &tukui_client)
        .await
        .expect("get_tukui_addons must succeed");
    let elvui = tukui_addons
        .iter()
        .find(|a| a.slug.eq_ignore_ascii_case("elvui"))
        .expect("ElvUI must be present in Tukui API");
    let forever_prefix = version_prefix_for("forever", Some("1.60.1"));
    assert!(tukui_supports(elvui, forever_prefix.as_deref()), "ElvUI should support 1.60.x");

    // 2. GitHub live API (BigWigsMods/BigWigs)
    let gh_client = create_github_client().expect("create_github_client");
    let gh_rel = get_github_latest_release(&policy, &gh_client, "BigWigsMods", "BigWigs", None)
        .await
        .expect("BigWigsMods/BigWigs latest release must succeed");
    assert!(!gh_rel.tag_name.is_empty());
    assert!(!gh_rel.assets.is_empty());

    // 3. Instawow Catalogue live fetch
    let cf_client = create_cf_client().expect("create_cf_client");
    let temp = tempfile::tempdir().unwrap();
    let cat = load_or_refresh_catalogue(&policy, &cf_client, temp.path())
        .await
        .expect("catalogue refresh must succeed");
    assert!(cat.get_id_by_slug("details").is_some());
    assert!(cat.get_id_by_slug("ace3").is_some());

    // 4. CurseForge mod files API (DBM mod 3358)
    let files = get_cf_files(&policy, &cf_client, 3358, 1, Some(517))
        .await
        .expect("CurseForge /mods/3358/files must succeed");
    assert!(!files.is_empty(), "DBM 3358 should return Retail files");
    let chosen = select_cf_file(&files, 1, 517, "12.");
    assert!(chosen.is_some(), "DBM should resolve a Retail 12.x file");
}
