# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Section registry: front-matter parsing, integrity, and validation."""

from __future__ import annotations

import pytest

from pi_dash.prompting import recipes, registry
from pi_dash.prompting.renderer import validate_syntax


@pytest.mark.unit
def test_registry_loaded_with_expected_sections():
    # 23 core sections (repo-context moved into the software work type as
    # software.context) + 15 locked Cloud Agent sections + 4 software
    # work-type sections + 3 general work-type sections.
    assert len(registry.REGISTRY) == 45
    for key in (
        "intro",
        "relationships",
        "pidash-cli",
        "review-cycle",
        "test-intro",
        "test-cycle",
        "scheduler-task",
        "task-lifecycle",
        "workpad-context",
        "software.context",
        "software.execute",
        "software.review",
        "software.test",
    ):
        assert key in registry.REGISTRY


@pytest.mark.unit
def test_every_section_has_valid_customizable_flag():
    for section in registry.all_sections():
        assert section.customizable in {
            registry.CUSTOMIZABLE_LOCKED,
            registry.CUSTOMIZABLE_WORKSPACE,
            registry.CUSTOMIZABLE_OVERRIDABLE,
        }


@pytest.mark.unit
def test_locked_and_overridable_classification():
    assert registry.get_section("pidash-cli").is_locked
    assert registry.get_section("ending-run").is_locked
    assert registry.get_section("implementation").is_overridable
    assert registry.get_section("review-cycle").is_overridable


@pytest.mark.unit
def test_pidash_cli_documents_folded_comments():
    body = registry.get_section("pidash-cli").default_body
    assert "--fold" in body
    assert "omitted from future agent-run task prompts" in body
    assert "never folds comments automatically" in body


@pytest.mark.unit
def test_pidash_cli_documents_page_writes():
    body = registry.get_section("pidash-cli").default_body
    for command in ("pidash page create", "pidash page update", "pidash page archive"):
        assert command in body
    assert "--body-file -" in body


@pytest.mark.unit
def test_customizable_tier_capabilities():
    """The three tiers map to (workspace-override, personal-override) capability."""
    locked = registry.PromptSection("k", "T", registry.CUSTOMIZABLE_LOCKED, "b\n")
    assert locked.is_locked
    assert not locked.allows_workspace_override
    assert not locked.allows_personal_override

    ws_only = registry.PromptSection("k", "T", registry.CUSTOMIZABLE_WORKSPACE, "b\n")
    assert not ws_only.is_locked
    assert not ws_only.is_overridable
    assert ws_only.allows_workspace_override
    assert not ws_only.allows_personal_override

    open_ = registry.PromptSection("k", "T", registry.CUSTOMIZABLE_OVERRIDABLE, "b\n")
    assert open_.is_overridable
    assert open_.allows_workspace_override
    assert open_.allows_personal_override


@pytest.mark.unit
def test_every_section_body_is_valid_jinja():
    for section in registry.all_sections():
        # Raises PromptSyntaxError on bad syntax — must not raise.
        validate_syntax(section.default_body)


@pytest.mark.unit
def test_every_recipe_key_exists_in_registry():
    for kind, entries in recipes.RECIPES.items():
        for entry in entries:
            if isinstance(entry, recipes.Slot):
                continue  # resolved per work type; covered by test_work_types
            assert entry in registry.REGISTRY, f"{kind} references missing {entry}"


@pytest.mark.unit
def test_section_key_matches_file_location():
    for section in registry.all_sections():
        if "." in section.key:
            work_type, _, slot = section.key.partition(".")
            path = registry.WORK_TYPES_DIR / work_type / f"{slot}.md"
        else:
            path = registry.SECTIONS_DIR / f"{section.key}.md"
        assert path.exists()


@pytest.mark.unit
def test_get_section_unknown_raises():
    with pytest.raises(registry.PromptRegistryError):
        registry.get_section("does-not-exist")


@pytest.mark.unit
def test_parse_front_matter_rejects_missing_block(tmp_path):
    bad = tmp_path / "bad.md"
    bad.write_text("no front matter here\n", encoding="utf-8")
    with pytest.raises(registry.PromptRegistryError):
        registry._parse_front_matter(bad)


@pytest.mark.unit
def test_parse_front_matter_rejects_unknown_customizable(tmp_path):
    bad = tmp_path / "x.md"
    bad.write_text("---\nkey: x\ntitle: X\ncustomizable: sometimes\n---\nbody\n", encoding="utf-8")
    with pytest.raises(registry.PromptRegistryError):
        registry._parse_front_matter(bad)


@pytest.mark.unit
def test_parse_front_matter_rejects_key_filename_mismatch(tmp_path):
    bad = tmp_path / "wrongname.md"
    bad.write_text(
        "---\nkey: rightname\ntitle: X\ncustomizable: locked\n---\nbody\n",
        encoding="utf-8",
    )
    with pytest.raises(registry.PromptRegistryError):
        registry._parse_front_matter(bad)


@pytest.mark.unit
def test_parse_front_matter_requires_all_fields(tmp_path):
    bad = tmp_path / "y.md"
    bad.write_text("---\nkey: y\n---\nbody\n", encoding="utf-8")
    with pytest.raises(registry.PromptRegistryError):
        registry._parse_front_matter(bad)
