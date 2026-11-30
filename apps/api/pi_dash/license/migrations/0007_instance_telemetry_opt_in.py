# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

from django.db import migrations, models


def turn_off_unclaimed_telemetry(apps, schema_editor):
    """An instance nobody has claimed yet never chose telemetry; turn it off.

    Claimed instances keep whatever their admin chose.
    """
    Instance = apps.get_model("license", "Instance")
    Instance.objects.filter(is_setup_done=False).update(is_telemetry_enabled=False)


class Migration(migrations.Migration):
    dependencies = [
        ("license", "0006_instance_is_current_version_deprecated"),
    ]

    operations = [
        migrations.AlterField(
            model_name="instance",
            name="is_telemetry_enabled",
            field=models.BooleanField(default=False),
        ),
        migrations.RunPython(turn_off_unclaimed_telemetry, migrations.RunPython.noop),
    ]
