# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from datetime import timedelta

from django.db import transaction
from django.db.models import Count, Exists, Max, OuterRef, Q
from django.utils import timezone
from rest_framework import status
from rest_framework.permissions import IsAuthenticated
from rest_framework.response import Response
from rest_framework.views import APIView

from pi_dash.authentication.session import BaseSessionAuthentication
from pi_dash.runner.models import (
    AgentRun,
    DevMachine,
    MachineSession,
    MachineToken,
    Pod,
    Runner,
    RunnerStatus,
    Visibility,
)
from pi_dash.runner.serializers import DevMachineSerializer, RunnerSerializer
from pi_dash.runner.services.matcher import (
    BUSY_STATUSES,
    NON_TERMINAL_STATUSES,
    drain_for_runner_by_id,
)
from pi_dash.runner.services.permissions import (
    can_manage_runner,
    can_view_dev_machine,
    can_view_runner,
    is_workspace_member,
    runner_visible_to_user_q,
)
from pi_dash.runner.services.pubsub import (
    close_runner_session,
    send_runner_revoke,
)
from pi_dash.runner.services.runner_delete import (
    delete_dev_machine as delete_dev_machine_svc,
    delete_runner as delete_runner_svc,
    parse_purge_local,
)

# A machine counts as "control online" (able to execute cloud-pushed
# commands) when its control session polled within this window. Polls
# refresh last_seen_at every LONG_POLL_INTERVAL_SECS (25s); 90s gives
# three missed cycles of slack before the UI stops offering the machine.
_CONTROL_PRESENCE_WINDOW = timedelta(seconds=90)


def _control_online_subquery():
    return Exists(
        MachineSession.objects.filter(
            dev_machine_id=OuterRef("pk"),
            revoked_at__isnull=True,
            last_seen_at__gte=timezone.now() - _CONTROL_PRESENCE_WINDOW,
        )
    )


class DevMachineListEndpoint(APIView):
    """List the caller's dev machines that are attached to a workspace.

    ``DevMachine`` is user-scoped, but the product page is workspace-scoped.
    A machine appears here when it has at least one visible runner or known
    machine token in the requested workspace.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def get(self, request):
        workspace_id = request.query_params.get("workspace")
        if not workspace_id:
            return Response(
                {"error": "workspace is required"},
                status=status.HTTP_400_BAD_REQUEST,
            )
        if not is_workspace_member(request.user, workspace_id):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)

        runner_machine_ids = (
            Runner.objects.filter(
                workspace_id=workspace_id,
                owner=request.user,
                visibility=Visibility.PRIVATE,
                dev_machine__isnull=False,
            )
            .values_list("dev_machine_id", flat=True)
            .distinct()
        )
        token_machine_ids = (
            MachineToken.objects.filter(
                workspace_id=workspace_id,
                user=request.user,
                dev_machine__isnull=False,
            )
            .values_list("dev_machine_id", flat=True)
            .distinct()
        )
        workspace_runner_filter = Q(
            runners__workspace_id=workspace_id,
            runners__owner=request.user,
            runners__visibility=Visibility.PRIVATE,
        )
        online_runner_filter = workspace_runner_filter & Q(
            runners__revoked_at__isnull=True,
            runners__status__in=[RunnerStatus.ONLINE, RunnerStatus.BUSY],
        )
        qs = (
            DevMachine.objects.filter(
                Q(id__in=runner_machine_ids) | Q(id__in=token_machine_ids),
                owner=request.user,
                visibility=Visibility.PRIVATE,
            )
            .annotate(
                runner_count=Count("runners", filter=workspace_runner_filter, distinct=True),
                online_runner_count=Count("runners", filter=online_runner_filter, distinct=True),
                last_heartbeat_at=Max("runners__last_heartbeat_at", filter=workspace_runner_filter),
                control_online=_control_online_subquery(),
            )
            .order_by("-last_seen_at", "-created_at")
        )
        return Response(DevMachineSerializer(qs, many=True).data)


def _request_workspace_id(request):
    return (request.data.get("workspace") or request.query_params.get("workspace") or "").strip()


def _machine_is_in_workspace_scope(user, machine: DevMachine, workspace_id) -> bool:
    """True when the workspace-scoped dev-machine page may act on machine."""
    if not can_view_dev_machine(user, machine):
        return False
    runner_exists = Runner.objects.filter(
        workspace_id=workspace_id,
        owner=user,
        visibility=Visibility.PRIVATE,
        dev_machine=machine,
    ).exists()
    token_exists = MachineToken.objects.filter(
        workspace_id=workspace_id,
        user=user,
        dev_machine=machine,
    ).exists()
    return runner_exists or token_exists


def _serialize_dev_machine(machine: DevMachine, user, workspace_id):
    workspace_runner_filter = Q(
        runners__workspace_id=workspace_id,
        runners__owner=user,
        runners__visibility=Visibility.PRIVATE,
    )
    online_runner_filter = workspace_runner_filter & Q(
        runners__revoked_at__isnull=True,
        runners__status__in=[RunnerStatus.ONLINE, RunnerStatus.BUSY],
    )
    row = (
        DevMachine.objects.filter(pk=machine.pk)
        .annotate(
            runner_count=Count("runners", filter=workspace_runner_filter, distinct=True),
            online_runner_count=Count("runners", filter=online_runner_filter, distinct=True),
            last_heartbeat_at=Max("runners__last_heartbeat_at", filter=workspace_runner_filter),
            control_online=_control_online_subquery(),
        )
        .first()
    )
    return DevMachineSerializer(row or machine).data


class DevMachineRevokeEndpoint(APIView):
    """Revoke a dev machine and invalidate all active tokens for it."""

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def post(self, request, machine_id):
        workspace_id = _request_workspace_id(request)
        if not workspace_id:
            return Response(
                {"error": "workspace is required"},
                status=status.HTTP_400_BAD_REQUEST,
            )
        if not is_workspace_member(request.user, workspace_id):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)

        with transaction.atomic():
            machine = DevMachine.objects.select_for_update().filter(pk=machine_id).first()
            if machine is None or not _machine_is_in_workspace_scope(request.user, machine, workspace_id):
                return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)

            now = timezone.now()
            if machine.revoked_at is None:
                machine.revoked_at = now
                machine.save(update_fields=["revoked_at", "updated_at"])
            MachineToken.objects.filter(dev_machine=machine, revoked_at__isnull=True).update(revoked_at=now)
            # "Remove this computer" revokes both credentials (design §11).
            from pi_dash.runner.models import EngineCredentialRevokeReason
            from pi_dash.runner.services.engine_credentials import revoke_engine_credential

            revoke_engine_credential(machine, reason=EngineCredentialRevokeReason.MACHINE_REMOVED)
            runners = list(Runner.objects.select_for_update().filter(dev_machine=machine, revoked_at__isnull=True))

            # Enqueue before Runner.revoke() closes sessions; this mirrors runner-delete.
            for runner in runners:
                send_runner_revoke(runner.pk, reason="dev machine revoked")
            for runner in runners:
                runner.revoke(reason="dev_machine_revoked")
                close_runner_session(runner.pk)

        return Response(_serialize_dev_machine(machine, request.user, workspace_id), status=status.HTTP_200_OK)


class DevMachineRotateEndpoint(APIView):
    """Invalidate active dev-machine tokens without revoking the machine row."""

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def post(self, request, machine_id):
        workspace_id = _request_workspace_id(request)
        if not workspace_id:
            return Response(
                {"error": "workspace is required"},
                status=status.HTTP_400_BAD_REQUEST,
            )
        if not is_workspace_member(request.user, workspace_id):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)

        with transaction.atomic():
            machine = DevMachine.objects.select_for_update().filter(pk=machine_id).first()
            if machine is None or not _machine_is_in_workspace_scope(request.user, machine, workspace_id):
                return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
            if machine.revoked_at is not None:
                return Response(
                    {"error": "dev_machine_revoked"},
                    status=status.HTTP_409_CONFLICT,
                )

            now = timezone.now()
            MachineToken.objects.filter(dev_machine=machine, revoked_at__isnull=True).update(revoked_at=now)
            runner_ids = list(
                Runner.objects.filter(dev_machine=machine, revoked_at__isnull=True).values_list("pk", flat=True)
            )
            for runner_id in runner_ids:
                send_runner_revoke(runner_id, reason="machine token rotated")
                close_runner_session(runner_id)

        return Response(_serialize_dev_machine(machine, request.user, workspace_id), status=status.HTTP_200_OK)


class DevMachineDeleteEndpoint(APIView):
    """``DELETE /api/runners/dev-machines/<machine_id>/`` — hard-delete a
    dev-machine connection.

    The destructive counterpart to revoke: revoke leaves the machine in
    the list marked revoked (history preserved); delete removes the
    connection entirely — its tokens are invalidated, its runners are torn
    down, and the machine row is dropped so it disappears from the page.

    Owner-scoped like every other dev-machine action (the machine must be
    in the caller's workspace scope). Accepts a ``?purge_local=true|false``
    query flag (default ``true``) with the same semantics as the
    runner-delete endpoint.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def delete(self, request, machine_id):
        workspace_id = _request_workspace_id(request)
        if not workspace_id:
            return Response(
                {"error": "workspace is required"},
                status=status.HTTP_400_BAD_REQUEST,
            )
        if not is_workspace_member(request.user, workspace_id):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
        try:
            purge_local = parse_purge_local(request.query_params)
        except ValueError as exc:
            return Response({"error": str(exc)}, status=status.HTTP_400_BAD_REQUEST)

        machine = DevMachine.objects.filter(pk=machine_id).first()
        if machine is None or not _machine_is_in_workspace_scope(request.user, machine, workspace_id):
            return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)

        delete_dev_machine_svc(machine, purge_local=purge_local)
        return Response(status=status.HTTP_204_NO_CONTENT)

    #: Owner-settable machine fields: the built-in engine controls
    #: (``built_engine_as_runner`` design §8) and the machine's name (§4.10).
    #: ``engine_auto_pause_reason`` is server-set and read-only.
    FIELDS = ("engine_paused_by_owner", "engine_team_runs", "label")

    def patch(self, request, machine_id):
        """``PATCH /api/runners/dev-machines/<machine_id>/`` — owner controls.

        Owner only (a machine is user-scoped and private). Body may carry
        ``engine_paused_by_owner`` / ``engine_team_runs`` (booleans) and
        ``label`` (the machine's name; empty resets it to the hostname, and
        renames its engine runners everywhere they are shown). Pausing
        releases the machine's engines' queued locality pins to their pods
        in the same transaction; resuming drains them.
        """
        from pi_dash.runner.services.machine_identity import (
            MachineControlError,
            parse_machine_controls,
            update_machine_controls,
        )

        workspace_id = _request_workspace_id(request)
        if not workspace_id:
            return Response(
                {"error": "workspace is required"},
                status=status.HTTP_400_BAD_REQUEST,
            )
        if not is_workspace_member(request.user, workspace_id):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
        try:
            values = parse_machine_controls(request.data, self.FIELDS)
        except MachineControlError as exc:
            return Response({"error": exc.code}, status=exc.http_status)
        machine = DevMachine.objects.filter(pk=machine_id).first()
        if machine is None or not _machine_is_in_workspace_scope(request.user, machine, workspace_id):
            return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
        try:
            machine = update_machine_controls(machine_id, request.user, values)
        except MachineControlError as exc:
            return Response({"error": exc.code}, status=exc.http_status)
        return Response(_serialize_dev_machine(machine, request.user, workspace_id), status=status.HTTP_200_OK)


class RunnerListEndpoint(APIView):
    """List runners in a workspace.

    Private runners are visible only to their owner, even within a shared
    workspace. Optional ``?pod=<uuid>`` filter narrows to a single pod;
    optional ``?project=<uuid>`` narrows to every pod owned by that project
    (a project may own several pods), which is how the project-scoped AI
    Workers panel filters this list.

    ``?project=<uuid>`` alone is enough — like the pod list endpoint, the
    project wins and its workspace is used, so the old web's Runs-on picker
    works without a ``workspace`` param. ``?workspace=`` alone still scopes
    to the whole workspace; neither is 400.

    Optional ``?assignable_for=<issue-id | "new">`` (design §7.4) adds the
    per-row eligibility read: ``assignable``, ``not_assignable_code``,
    ``is_busy`` and ``queue_depth``.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def get(self, request):
        project_id = request.query_params.get("project")
        workspace_id = request.query_params.get("workspace")
        if project_id:
            from pi_dash.db.models.project import Project

            project = Project.objects.filter(pk=project_id).first()
            if project is None:
                return Response(
                    {"error": "project not found"},
                    status=status.HTTP_404_NOT_FOUND,
                )
            # ``project`` wins: the workspace used is the project's
            # workspace, so a mismatched ``workspace`` param cannot widen
            # what is visible.
            workspace_id = project.workspace_id
        elif not workspace_id:
            return Response(
                {"error": "project or workspace is required"},
                status=status.HTTP_400_BAD_REQUEST,
            )
        if not is_workspace_member(request.user, workspace_id):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
        qs = (
            Runner.objects.filter(workspace_id=workspace_id)
            .filter(runner_visible_to_user_q(request.user))
            # ``pod__project`` and ``dev_machine`` are read by the runner
            # serializer's nested mini serializers; join them to avoid N+1.
            .select_related("pod__project", "dev_machine")
            .order_by("-updated_at")
        )
        pod_id = request.query_params.get("pod")
        if pod_id:
            qs = qs.filter(pod_id=pod_id)
        # Built-in engine runners are listed like any other runner, labelled
        # by machine (built_engine_as_runner §11); lists stay owner-only.
        if project_id:
            qs = qs.filter(pod__project_id=project_id)
        context = {"request": request}
        assignable_for = request.query_params.get("assignable_for")
        if assignable_for is not None:
            from pi_dash.db.models.issue import Issue

            try:
                issue = None if assignable_for == "new" else Issue.objects.filter(pk=assignable_for).first()
            except (ValueError, TypeError):
                issue = None
                assignable_for = "new"
            context["assignable_issue"] = issue
            context["user"] = request.user
        return Response(RunnerSerializer(qs, many=True, context=context).data)


class RunnerDetailEndpoint(APIView):
    """Read a single runner; supports PATCH for pod move and rename."""

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def _get_runner(self, request, runner_id):
        runner = (
            Runner.objects.select_related("pod__project", "dev_machine").filter(pk=runner_id).first()
        )
        if runner is None:
            return None
        if not is_workspace_member(request.user, runner.workspace_id):
            return False
        if not can_view_runner(request.user, runner):
            return None
        return runner

    def get(self, request, runner_id):
        runner = self._get_runner(request, runner_id)
        if runner is None:
            return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
        if runner is False:
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
        return Response(RunnerSerializer(runner).data)

    def patch(self, request, runner_id):
        runner = self._get_runner(request, runner_id)
        if runner is None:
            return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
        if runner is False:
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
        if not can_manage_runner(request.user, runner):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)

        updates: list[str] = []
        if "name" in request.data:
            new_name = (request.data.get("name") or "").strip()
            if not new_name:
                return Response(
                    {"error": "name cannot be empty"},
                    status=status.HTTP_400_BAD_REQUEST,
                )
            runner.name = new_name
            updates.append("name")
        pod_dispatch_changed = False
        if "pod_dispatch" in request.data:
            from pi_dash.runner.models import RunnerPodDispatch

            new_dispatch = request.data.get("pod_dispatch")
            if new_dispatch not in RunnerPodDispatch.values:
                return Response(
                    {"error": "pod_dispatch must be one of: " + ", ".join(RunnerPodDispatch.values)},
                    status=status.HTTP_400_BAD_REQUEST,
                )
            if new_dispatch != runner.pod_dispatch:
                runner.pod_dispatch = new_dispatch
                updates.append("pod_dispatch")
                pod_dispatch_changed = True
        new_pod_id = request.data.get("pod") if "pod" in request.data else None
        # Hold the pod lock for the duration of the runner save so a concurrent
        # pod soft-delete cannot leave the runner pointing at an inactive pod.
        if "pod" in request.data:
            with transaction.atomic():
                new_pod = Pod.objects.select_for_update().filter(pk=new_pod_id).first()
                if new_pod is None:
                    return Response(
                        {"error": "pod does not exist or has been deleted"},
                        status=status.HTTP_400_BAD_REQUEST,
                    )
                if new_pod.workspace_id != runner.workspace_id:
                    return Response(
                        {"error": "pod is in a different workspace"},
                        status=status.HTTP_400_BAD_REQUEST,
                    )
                # An engine runner is one per machine and project, so it
                # only moves between pods of its own project (design §7).
                if runner.is_engine and runner.pod is not None and new_pod.project_id != runner.pod.project_id:
                    return Response(
                        {
                            "error": "a built-in engine runner can only move between pods of its project",
                            "code": "engine_runner_project_fixed",
                        },
                        status=status.HTTP_400_BAD_REQUEST,
                    )
                is_real_move = new_pod.id != runner.pod_id
                # Cross-project move (§13.1, §23.4): refused while any issue
                # is dedicated to the runner — I1/E2 would break. Same-project
                # moves follow the runner (§13.1): assigned_pod tracks it below.
                if is_real_move:
                    old_project_id = runner.pod.project_id if runner.pod is not None else None
                    if new_pod.project_id != old_project_id:
                        from pi_dash.db.models.issue import Issue

                        dedicated_issues = list(
                            Issue.objects.filter(assigned_runner=runner).values_list("id", "name")[:20]
                        )
                        if dedicated_issues:
                            return Response(
                                {
                                    "error": "runner has assigned issues; clear their dedicated runner first",
                                    "code": "runner_has_assigned_issues",
                                    "issues": [{"id": str(i), "name": n} for i, n in dedicated_issues],
                                },
                                status=status.HTTP_409_CONFLICT,
                            )
                # Refuse to move a runner that has a non-terminal run *bound*
                # to it — either one it is actively serving (``runner=``) or
                # one reserved for it (``pinned_runner=``, e.g. a queued or
                # paused follow-up). A run's pod FK is immutable, so a move
                # would strand that run in the old pod: the new pod's queue
                # can't see it (``next_for_runner`` only scans the runner's
                # current pod) and the old pod's drain skips pinned runs, so it
                # never dispatches. Unpinned queued runs are NOT bound to this
                # runner (any runner in the pod can take them), so they don't
                # block. Only a real move is guarded — re-sending the current
                # pod stays a no-op. Mirrors the issue-side reassignment guard,
                # which also keys on NON_TERMINAL_STATUSES.
                if new_pod.id != runner.pod_id and AgentRun.objects.filter(
                    Q(runner=runner) | Q(pinned_runner=runner),
                    status__in=NON_TERMINAL_STATUSES,
                ).exists():
                    return Response(
                        {
                            "error": "runner has an in-flight or queued run; wait for it to finish or cancel it first",
                            "code": "runner_busy",
                        },
                        status=status.HTTP_409_CONFLICT,
                    )
                runner.pod = new_pod
                updates.append("pod")
                runner.save(update_fields=list(set(updates + ["updated_at"])))
                # §13.1 follow: dedicated issues move with the runner.
                if is_real_move:
                    from pi_dash.db.models.issue import Issue

                    Issue.objects.filter(assigned_runner=runner).update(assigned_pod=new_pod)
                if pod_dispatch_changed:
                    self._apply_pod_dispatch_change(runner)
        elif updates:
            with transaction.atomic():
                runner.save(update_fields=list(set(updates + ["updated_at"])))
                if pod_dispatch_changed:
                    self._apply_pod_dispatch_change(runner)
        return Response(RunnerSerializer(runner).data)

    @staticmethod
    def _apply_pod_dispatch_change(runner):
        """Turning an engine's pod work off releases its queued locality pins
        to the pod in the same transaction; turning it on lets it take pod
        work at once (design §7)."""
        from pi_dash.runner.models import RunnerPodDispatch
        from pi_dash.runner.services.dispatch_rules import release_locality_pins

        if runner.pod_dispatch == RunnerPodDispatch.PINNED_ONLY:
            if runner.is_engine:
                release_locality_pins([runner.pk])
        else:
            transaction.on_commit(lambda rid=runner.pk: drain_for_runner_by_id(rid))

    def delete(self, request, runner_id):
        """Hard-delete a runner. Cancels in-flight runs first so historic
        AgentRuns are tombstoned (status=cancelled, ended_at set), then
        drops the row. AgentRun.runner is ``SET_NULL`` so historic runs
        survive with a null FK.

        Accepts a ``?purge_local=true|false`` query flag (default:
        ``true``). When true the daemon receives a ``remove_runner``
        frame and cascades the teardown to local state (data dir +
        ``[[runner]]`` block in ``config.toml``); when false a plain
        ``revoke`` frame is emitted and the local install is left
        untouched.
        """
        runner = Runner.objects.filter(pk=runner_id).first()
        if runner is None:
            return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
        if not can_view_runner(request.user, runner):
            return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
        if not can_manage_runner(request.user, runner):
            return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
        try:
            purge_local = parse_purge_local(request.query_params)
        except ValueError as exc:
            return Response({"error": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        delete_runner_svc(runner, purge_local=purge_local)
        return Response(status=status.HTTP_204_NO_CONTENT)


class RunnerRevokeEndpoint(APIView):
    """``POST /api/runners/<runner_id>/revoke/`` — hard-revoke without delete.

    Cascades to sessions, in-flight runs, and pinned follow-ups via
    ``Runner.revoke()``. Idempotent: a second call on an already-revoked
    row returns 200 with the current state without re-emitting the
    revoke control frame or re-closing the (already closed) session.
    Use this when an operator wants to stop a runner permanently but
    keep its history visible in the list. To attach replacement local
    execution capacity, add a new runner from the target authenticated
    machine with ``pidash runner add``.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def post(self, request, runner_id):
        # Hold the row lock across the read-then-revoke window so two
        # concurrent operator clicks don't both see ``revoked_at IS NULL``
        # and both fire the cascade + control frame.
        with transaction.atomic():
            runner = Runner.objects.select_for_update().filter(pk=runner_id).first()
            if runner is None:
                return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
            if not can_view_runner(request.user, runner):
                return Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
            if not can_manage_runner(request.user, runner):
                return Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
            already_revoked = runner.revoked_at is not None
            runner_pk = runner.pk
            if not already_revoked:
                runner.revoke(reason="manual_revoke")

        if not already_revoked:
            send_runner_revoke(runner_pk, reason="revoked by user")
            close_runner_session(runner_pk)
            runner.refresh_from_db()
        return Response(RunnerSerializer(runner).data)


def _lock_manageable_runner(request, runner_id):
    """Row-lock a runner for a pause/resume toggle.

    Returns ``(runner, None)`` or ``(None, error_response)``. Must be called
    inside ``transaction.atomic()``. The lock also waits out a drain that
    already picked this runner, so anything it assigned is visible to the
    caller's in-flight check.
    """
    runner = Runner.objects.select_for_update().filter(pk=runner_id).first()
    if runner is None or not can_view_runner(request.user, runner):
        return None, Response({"error": "not found"}, status=status.HTTP_404_NOT_FOUND)
    if not can_manage_runner(request.user, runner):
        return None, Response({"error": "forbidden"}, status=status.HTTP_403_FORBIDDEN)
    if runner.is_revoked:
        return None, Response(
            {"error": "runner is revoked", "code": "runner_revoked"},
            status=status.HTTP_409_CONFLICT,
        )
    return runner, None


def _serialize_toggled_runner(runner_pk, **extra):
    runner = Runner.objects.select_related("pod__project", "dev_machine").get(pk=runner_pk)
    return Response({**RunnerSerializer(runner).data, **extra})


class RunnerPauseEndpoint(APIView):
    """``POST /api/runners/<runner_id>/pause/`` — stop dispatching new work.

    Pausing is cloud-side only: the daemon keeps heartbeating, but every
    matcher path skips the runner and chat to it is refused. QUEUED local
    runs pinned to it go back to the pod queue so another runner can take
    them. Work the runner already holds is left alone and returned as
    ``in_flight_runs`` — including an ASSIGNED run it has not started yet,
    which it will still start — so the operator knows what will still run.
    Idempotent: pausing an already-paused runner keeps the original
    ``paused_at`` / ``paused_by``.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def post(self, request, runner_id):
        from pi_dash.runner.tasks import release_pins_for_paused_runner

        with transaction.atomic():
            runner, error = _lock_manageable_runner(request, runner_id)
            if error is not None:
                return error
            if runner.paused_at is None:
                runner.paused_at = timezone.now()
                runner.paused_by = request.user
                runner.save(update_fields=["paused_at", "paused_by", "updated_at"])
                transaction.on_commit(lambda rid=runner.pk: release_pins_for_paused_runner(rid))
            in_flight = [
                {"id": str(run_id), "status": run_status}
                for run_id, run_status in AgentRun.objects.filter(
                    runner=runner, status__in=BUSY_STATUSES
                ).values_list("id", "status")
            ]
        return _serialize_toggled_runner(runner.pk, in_flight_runs=in_flight)


class RunnerResumeEndpoint(APIView):
    """``POST /api/runners/<runner_id>/resume/`` — make a paused runner
    eligible again and immediately try to hand it queued work.

    The poll loop only drains on availability transitions, so without the
    explicit drain here a resumed idle runner would sit unused until some
    other trigger fired. Idempotent on a runner that is not paused.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def post(self, request, runner_id):
        with transaction.atomic():
            runner, error = _lock_manageable_runner(request, runner_id)
            if error is not None:
                return error
            if runner.paused_at is not None:
                runner.paused_at = None
                runner.paused_by = None
                runner.save(update_fields=["paused_at", "paused_by", "updated_at"])
                transaction.on_commit(lambda rid=runner.pk: drain_for_runner_by_id(rid))
        return _serialize_toggled_runner(runner.pk)


class RunnerSampleEndpoint(APIView):
    """``POST /api/runners/<runner_id>/sample/`` — run the first-run sample
    ticket on this runner (PDASHOSS01-395).

    Gives the runner's project its one sample issue, pinned to this runner,
    and one run on it. A repeated start on this runner returns its run in
    flight, or its run that already passed, with ``created: false`` and 200;
    a new run answers 201. A run in flight on another runner answers 409
    ``sample_running_elsewhere``. The runner checks the output itself; a verified result is posted on
    the issue and the issue moves to Done.
    """

    authentication_classes = [BaseSessionAuthentication]
    permission_classes = [IsAuthenticated]

    def post(self, request, runner_id):
        from pi_dash.runner.serializers import AgentRunSerializer
        from pi_dash.runner.services.sample import SampleStartError, start_sample

        try:
            started = start_sample(request.user, runner_id)
        except SampleStartError as exc:
            return Response({"error": exc.message, "code": exc.code}, status=exc.status)
        issue = started.issue
        run = AgentRun.objects.get(pk=started.run.pk)
        return Response(
            {
                "created": started.created,
                "issue": {
                    "id": str(issue.pk),
                    "project_id": str(issue.project_id),
                    "sequence_id": issue.sequence_id,
                    "name": issue.name,
                },
                "run": AgentRunSerializer(run).data,
            },
            status=status.HTTP_201_CREATED if started.created else status.HTTP_200_OK,
        )
