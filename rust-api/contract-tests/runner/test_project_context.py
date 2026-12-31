"""Runner project list carries `project_context` on Rust (PDASHOSS01-294).

Django has no such field (DIFF-85); the Rust runner project list returns
the stored context next to the description, empty while unset.
"""

from _harness.diffs import expect
from _harness.http import api_key_client

from .conftest import DAEMON


def test_runner_projects_carry_project_context(settings, seeder,
                                               daemon_world):
    project_id = daemon_world["project"]["id"]
    url = f"{DAEMON}/projects/"
    with api_key_client(settings.base_url,
                        daemon_world["api_token"]["token"]) as client:
        before = client.get(url).json()[0]
        assert before.get("project_context") == expect(
            "DIFF-85", django=None, rust="")

        seeder.db.execute(
            "UPDATE projects SET settings = %s::jsonb WHERE id = %s",
            ('{"project_context": "Never push to main."}', str(project_id)),
        )
        after = client.get(url).json()[0]
        assert after["description"] == before["description"]
        assert after.get("project_context") == expect(
            "DIFF-85", django=None, rust="Never push to main.")
