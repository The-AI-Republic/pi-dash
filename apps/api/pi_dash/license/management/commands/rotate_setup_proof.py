# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Issue a new one-time setup proof for claiming this instance.

The proof is printed once, to an interactive terminal only, and replaces any
proof issued before it. It works only while the instance has no admin.
"""

from django.core.management.base import BaseCommand, CommandError
from django.db import transaction
from django.utils import timezone

from pi_dash.license.models import Instance, InstanceAdmin
from pi_dash.license.utils.setup_proof import new_setup_proof


class Command(BaseCommand):
    help = (
        "Issue a new one-time setup proof for the first-admin claim and "
        "invalidate the previous one. Prints the proof once, to an "
        "interactive terminal only."
    )

    def handle(self, *args, **options):
        # Refuse before generating anything: the proof must not end up in a
        # pipe, a log file or CI output.
        if not self.stdout.isatty():
            raise CommandError(
                "Refusing to print a setup proof to a non-interactive output. "
                "Run this command from an interactive terminal."
            )

        with transaction.atomic():
            instance = Instance.objects.select_for_update().first()
            if instance is None:
                raise CommandError("The instance is not registered yet.")
            if instance.is_setup_done or InstanceAdmin.objects.filter(instance=instance).exists():
                raise CommandError("Setup is already complete; there is nothing to claim.")

            proof, digest = new_setup_proof()
            instance.setup_proof_hash = digest
            instance.setup_proof_issued_at = timezone.now()
            instance.save(update_fields=["setup_proof_hash", "setup_proof_issued_at", "updated_at"])

        self.stdout.write("Setup proof (shown once; any earlier proof no longer works):")
        self.stdout.write(proof)
        self.stdout.write("Enter it in the setup form to create the first admin account.")
