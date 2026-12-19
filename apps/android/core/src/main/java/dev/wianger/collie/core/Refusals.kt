package dev.wianger.collie.core

import android.content.res.Resources

/**
 * What to tell the user about a refusal, in their language. The host's
 * own account is shown only where it is all there is to say: an agent's
 * words, a failure only the host can describe, or a refusal without a code.
 */
fun Outcome.Refused.describe(resources: Resources): String =
    when (val why = why) {
        is Why.NoSuchAgent -> resources.getString(R.string.refused_no_such_agent, why.agent)
        is Why.NotADirectory -> resources.getString(R.string.refused_not_a_directory, why.path)
        is Why.NoSuchRepository -> resources.getString(R.string.refused_no_such_repository, why.repo)
        is Why.NoSuchHost -> resources.getString(R.string.refused_no_such_host, why.host)
        is Why.UnreachableHost -> resources.getString(R.string.refused_unreachable_host, why.host)
        Why.NoSuchSession -> resources.getString(R.string.refused_no_such_session)
        Why.SessionNotLive -> resources.getString(R.string.refused_session_not_live)
        Why.SessionLive -> resources.getString(R.string.refused_session_live)
        Why.SessionStarting -> resources.getString(R.string.refused_session_starting)
        Why.HostStarting -> resources.getString(R.string.refused_host_starting)
        Why.WorkerGone -> resources.getString(R.string.refused_worker_gone)
        Why.WorkerSilent -> resources.getString(R.string.refused_worker_silent)
        Why.LaunchFailed -> resources.getString(R.string.refused_launch_failed, detail)
        Why.NoSuchApproval -> resources.getString(R.string.refused_no_such_approval)
        Why.TurnNotRunning -> resources.getString(R.string.refused_turn_not_running)
        Why.Agent -> resources.getString(R.string.refused_agent, detail)
        Why.NoListing -> resources.getString(R.string.refused_no_listing)
        Why.LinkLost -> resources.getString(R.string.refused_link_lost)
        Why.DirectPathOnly -> resources.getString(R.string.refused_direct_path_only)
        Why.NoScreen -> resources.getString(R.string.refused_no_screen)
        Why.ScreenOff -> resources.getString(R.string.refused_screen_off)
        Why.ScreenBusy -> resources.getString(R.string.refused_screen_busy)
        Why.ScreenFailed -> resources.getString(R.string.refused_screen_failed, detail)
        Why.BadPin -> resources.getString(R.string.refused_bad_pin)
        Why.PairingFailed -> resources.getString(R.string.refused_pairing_failed)
        Why.SearchFailed -> resources.getString(R.string.refused_search_failed)
        Why.NotARepository -> resources.getString(R.string.refused_not_a_repository)
        Why.NotAWorktree -> resources.getString(R.string.refused_not_a_worktree)
        Why.SessionClosed -> resources.getString(R.string.refused_session_closed)
        Why.SessionBusy -> resources.getString(R.string.refused_session_busy)
        Why.BadTitle -> resources.getString(R.string.refused_bad_title)
        Why.SessionDeleted -> resources.getString(R.string.refused_session_deleted)
        Why.NoShellHere -> resources.getString(R.string.refused_no_shell_here)
        Why.ShellsOpen -> resources.getString(R.string.refused_shells_open)
        Why.WorkspaceShared -> resources.getString(R.string.refused_workspace_shared)
        Why.SnapshotInUse -> resources.getString(R.string.refused_snapshot_in_use)
        Why.TreeFull -> resources.getString(R.string.refused_tree_full)
        Why.WorkspaceChanged -> resources.getString(R.string.refused_workspace_changed)
        is Why.NoSuchBase -> resources.getString(R.string.refused_no_such_base, why.base)
        Why.NoSuchRun -> resources.getString(R.string.refused_no_such_run)
        Why.RunDiffers -> resources.getString(R.string.refused_run_differs)
        Why.RunSize -> resources.getQuantityString(R.plurals.refused_run_size, mostRunMembers(), mostRunMembers())
        Why.RunInUse -> resources.getString(R.string.refused_run_in_use)
        Why.NotServed -> resources.getString(R.string.refused_not_served)
        Why.Other -> detail
    }
