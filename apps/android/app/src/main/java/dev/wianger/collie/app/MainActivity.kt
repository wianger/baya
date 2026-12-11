package dev.wianger.collie.app

import android.Manifest
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.navigation.NavBackStackEntry
import androidx.navigation.NavGraph.Companion.findStartDestination
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import dev.wianger.collie.R
import dev.wianger.collie.app.licences.LicencesScreen
import dev.wianger.collie.core.Boot
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Highlights
import dev.wianger.collie.core.Launch
import dev.wianger.collie.core.TokenKind
import dev.wianger.collie.feature.hosts.HostsScreen
import dev.wianger.collie.feature.inbox.InboxScreen
import dev.wianger.collie.feature.screen.DesktopScreen
import dev.wianger.collie.feature.session.SessionScreen
import dev.wianger.collie.feature.terminal.TerminalScreen
import dev.wianger.collie.feature.terminal.TerminalsScreen
import dev.wianger.collie.ui.CodeHighlighter
import dev.wianger.collie.ui.CodeKind
import dev.wianger.collie.ui.CodeRun
import dev.wianger.collie.ui.CollieMotion
import dev.wianger.collie.ui.CollieTheme
import dev.wianger.collie.ui.LocalCodeHighlighter
import kotlinx.coroutines.flow.MutableStateFlow
import dev.wianger.collie.ui.R as Icons

class MainActivity : ComponentActivity() {
    /** A session a notification asked to open, until the navigator takes it. */
    private val launches = MutableStateFlow<Launch?>(null)

    private val askNotifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) {
            handle(intent)
            askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        setContent {
            CollieTheme {
                CompositionLocalProvider(LocalCodeHighlighter provides RustHighlighter) {
                    var boot by remember { mutableStateOf(Collie.boot(this)) }
                    when (val booted = boot) {
                        is Boot.Ready -> {
                            val navigator = rememberNavController()
                            LaunchedEffect(navigator) {
                                launches.collect { launch ->
                                    launch ?: return@collect
                                    navigator.navigate(sessionRoute(launch.host, launch.session))
                                    launches.value = null
                                }
                            }
                            App(booted.collie, navigator)
                        }
                        is Boot.StaleHosts ->
                            StaleHostsScreen(booted, reset = {
                                Collie.resetHosts(this).also { if (it is Got.Ok) boot = Collie.boot(this) }
                            })
                    }
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    /**
     * A notification opens its session; `adb shell am start … --es host
     * <address>` adds that host.
     */
    private fun handle(intent: Intent) {
        Launch.from(intent)?.let { launches.value = it }
        intent.getStringExtra(EXTRA_HOST)?.let { (Collie.boot(this) as? Boot.Ready)?.collie?.addHost(it) }
    }

    private companion object {
        const val EXTRA_HOST = "host"
    }
}

private enum class Tab(
    val route: String,
    val label: Int,
    val icon: Int,
) {
    Inbox("inbox", R.string.tab_inbox, Icons.drawable.ic_inbox),
    Terminals("terminals", R.string.tab_terminals, Icons.drawable.ic_square_terminal),
    Hosts("hosts", R.string.tab_hosts, Icons.drawable.ic_server),
}

private fun sessionRoute(
    host: String,
    session: String,
) = "session/$host/$session"

private const val TAB_FADE_MS = 150

private fun tabs(
    from: NavBackStackEntry,
    to: NavBackStackEntry,
) = Tab.entries.any { it.route == from.destination.route } && Tab.entries.any { it.route == to.destination.route }

private fun fade() = fadeIn(tween(TAB_FADE_MS))

/** About 28 dp on a phone, as a share of the width. */
private fun push(forward: Boolean) =
    slideInHorizontally(CollieMotion.StandardOffset) { if (forward) it / 14 else -it / 28 } +
        fadeIn(tween(CollieMotion.FADE_STANDARD_MS))

private fun leave(forward: Boolean) =
    slideOutHorizontally(CollieMotion.StandardOffset) { if (forward) -it / 28 else it / 14 } +
        fadeOut(tween(CollieMotion.FADE_FAST_MS))

@Composable
private fun App(
    collie: Collie,
    navigator: NavHostController,
) {
    val entry by navigator.currentBackStackEntryAsState()
    val route = entry?.destination?.route
    Scaffold(
        bottomBar = {
            // It slides away under a screen opened from a tab, rather than vanishing in a frame.
            AnimatedVisibility(
                visible = Tab.entries.any { it.route == route },
                enter = expandVertically(CollieMotion.StandardSize, expandFrom = Alignment.Top) + fadeIn(),
                exit = shrinkVertically(CollieMotion.StandardSize, shrinkTowards = Alignment.Top) + fadeOut(),
            ) {
                NavigationBar {
                    for (tab in Tab.entries) {
                        NavigationBarItem(
                            selected = route == tab.route,
                            onClick = {
                                navigator.navigate(tab.route) {
                                    popUpTo(navigator.graph.findStartDestination().id) { saveState = true }
                                    launchSingleTop = true
                                    restoreState = true
                                }
                            },
                            icon = { Icon(painterResource(tab.icon), null) },
                            label = { Text(stringResource(tab.label)) },
                        )
                    }
                }
            }
        },
    ) { padding ->
        NavHost(
            navigator,
            startDestination = Tab.Inbox.route,
            // Tabs cross-fade in place; a screen opened from one slides in a
            // little from the side, and back reverses it.
            enterTransition = {
                if (tabs(initialState, targetState)) fade() else push(forward = true)
            },
            exitTransition = {
                if (tabs(initialState, targetState)) fadeOut(tween(TAB_FADE_MS)) else leave(forward = true)
            },
            popEnterTransition = {
                if (tabs(initialState, targetState)) fade() else push(forward = false)
            },
            popExitTransition = {
                if (tabs(initialState, targetState)) fadeOut(tween(TAB_FADE_MS)) else leave(forward = false)
            },
            // Only the bottom bar's inset is taken here; screens draw their own top bars.
            modifier =
                PaddingValues(bottom = padding.calculateBottomPadding()).let {
                    Modifier.padding(it).consumeWindowInsets(it)
                },
        ) {
            composable(Tab.Inbox.route) {
                InboxScreen(collie, onOpen = { host, session -> navigator.navigate(sessionRoute(host, session)) })
            }
            composable(Tab.Terminals.route) {
                TerminalsScreen(collie, onOpen = { host, terminal -> navigator.navigate("terminal/$host/$terminal") })
            }
            composable("terminal/{host}/{terminal}") { back ->
                val args = back.arguments
                TerminalScreen(
                    collie,
                    host = args?.getString("host").orEmpty(),
                    terminal = args?.getString("terminal")?.toIntOrNull() ?: 0,
                    onBack = { navigator.popBackStack() },
                )
            }
            composable(Tab.Hosts.route) {
                HostsScreen(
                    collie,
                    onDesktop = { host -> navigator.navigate("desktop/$host") },
                    onLicences = { navigator.navigate("licences") },
                )
            }
            composable("licences") { LicencesScreen(onBack = { navigator.popBackStack() }) }
            composable("desktop/{host}") { back ->
                DesktopScreen(
                    collie,
                    host = back.arguments?.getString("host").orEmpty(),
                    onBack = { navigator.popBackStack() },
                )
            }
            composable("session/{host}/{session}") { back ->
                val args = back.arguments
                SessionScreen(
                    collie,
                    host = args?.getString("host").orEmpty(),
                    session = args?.getString("session").orEmpty(),
                    onBack = { navigator.popBackStack() },
                )
            }
        }
    }
}

/** Code highlighted by the Rust core, in the design system's kinds. */
private val RustHighlighter =
    CodeHighlighter { code, language ->
        Highlights.of(code, language).map { token ->
            CodeRun(
                token.start,
                token.end,
                when (token.kind) {
                    TokenKind.Keyword -> CodeKind.Keyword
                    TokenKind.String -> CodeKind.String
                    TokenKind.Key -> CodeKind.Key
                    TokenKind.Comment -> CodeKind.Comment
                    TokenKind.Function -> CodeKind.Function
                    TokenKind.Type -> CodeKind.Type
                    TokenKind.Constant -> CodeKind.Constant
                    TokenKind.Property -> CodeKind.Property
                    TokenKind.Operator -> CodeKind.Operator
                    TokenKind.Punctuation -> CodeKind.Punctuation
                    TokenKind.Inserted -> CodeKind.Inserted
                    TokenKind.Deleted -> CodeKind.Deleted
                },
            )
        }
    }
