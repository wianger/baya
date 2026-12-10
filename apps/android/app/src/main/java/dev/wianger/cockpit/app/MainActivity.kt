package dev.wianger.cockpit.app

import android.Manifest
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.navigation.NavGraph.Companion.findStartDestination
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import dev.wianger.cockpit.R
import dev.wianger.cockpit.core.Boot
import dev.wianger.cockpit.core.Cockpit
import dev.wianger.cockpit.core.Got
import dev.wianger.cockpit.core.Launch
import dev.wianger.cockpit.feature.hosts.HostsScreen
import dev.wianger.cockpit.feature.inbox.InboxScreen
import dev.wianger.cockpit.feature.screen.DesktopScreen
import dev.wianger.cockpit.feature.session.SessionScreen
import dev.wianger.cockpit.feature.terminal.TerminalScreen
import dev.wianger.cockpit.feature.terminal.TerminalsScreen
import dev.wianger.cockpit.ui.CockpitTheme
import kotlinx.coroutines.flow.MutableStateFlow
import dev.wianger.cockpit.ui.R as Icons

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
            CockpitTheme {
                var boot by remember { mutableStateOf(Cockpit.boot(this)) }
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
                        App(booted.cockpit, navigator)
                    }
                    is Boot.StaleHosts ->
                        StaleHostsScreen(booted, reset = {
                            Cockpit.resetHosts(this).also { if (it is Got.Ok) boot = Cockpit.boot(this) }
                        })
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
        intent.getStringExtra(EXTRA_HOST)?.let { (Cockpit.boot(this) as? Boot.Ready)?.cockpit?.addHost(it) }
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

@Composable
private fun App(
    cockpit: Cockpit,
    navigator: NavHostController,
) {
    val entry by navigator.currentBackStackEntryAsState()
    val route = entry?.destination?.route
    Scaffold(
        bottomBar = {
            if (Tab.entries.any { it.route == route }) {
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
            // Only the bottom bar's inset is taken here; screens draw their own top bars.
            modifier =
                PaddingValues(bottom = padding.calculateBottomPadding()).let {
                    Modifier.padding(it).consumeWindowInsets(it)
                },
        ) {
            composable(Tab.Inbox.route) {
                InboxScreen(cockpit, onOpen = { host, session -> navigator.navigate(sessionRoute(host, session)) })
            }
            composable(Tab.Terminals.route) {
                TerminalsScreen(cockpit, onOpen = { host, terminal -> navigator.navigate("terminal/$host/$terminal") })
            }
            composable("terminal/{host}/{terminal}") { back ->
                val args = back.arguments
                TerminalScreen(
                    cockpit,
                    host = args?.getString("host").orEmpty(),
                    terminal = args?.getString("terminal")?.toIntOrNull() ?: 0,
                    onBack = { navigator.popBackStack() },
                )
            }
            composable(Tab.Hosts.route) {
                HostsScreen(cockpit, onDesktop = { host ->
                    navigator.navigate("desktop/$host")
                })
            }
            composable("desktop/{host}") { back ->
                DesktopScreen(
                    cockpit,
                    host = back.arguments?.getString("host").orEmpty(),
                    onBack = { navigator.popBackStack() },
                )
            }
            composable("session/{host}/{session}") { back ->
                val args = back.arguments
                SessionScreen(
                    cockpit,
                    host = args?.getString("host").orEmpty(),
                    session = args?.getString("session").orEmpty(),
                    onBack = { navigator.popBackStack() },
                )
            }
        }
    }
}
