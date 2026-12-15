package dev.wianger.collie.app

import android.Manifest
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.Crossfade
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.lifecycleScope
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import dev.wianger.collie.R
import dev.wianger.collie.app.licences.LicencesScreen
import dev.wianger.collie.core.Boot
import dev.wianger.collie.core.Collie
import dev.wianger.collie.core.FileSource
import dev.wianger.collie.core.Got
import dev.wianger.collie.core.Highlights
import dev.wianger.collie.core.Launch
import dev.wianger.collie.core.TokenKind
import dev.wianger.collie.feature.hosts.HostsScreen
import dev.wianger.collie.feature.inbox.InboxScreen
import dev.wianger.collie.feature.inbox.RunScreen
import dev.wianger.collie.feature.screen.DesktopScreen
import dev.wianger.collie.feature.session.ChangesScreen
import dev.wianger.collie.feature.session.SessionScreen
import dev.wianger.collie.feature.session.ViewerScreen
import dev.wianger.collie.feature.session.sweepShared
import dev.wianger.collie.feature.terminal.TerminalScreen
import dev.wianger.collie.feature.terminal.TerminalsScreen
import dev.wianger.collie.ui.CodeHighlighter
import dev.wianger.collie.ui.CodeKind
import dev.wianger.collie.ui.CodeRun
import dev.wianger.collie.ui.CodeSource
import dev.wianger.collie.ui.CollieTheme
import dev.wianger.collie.ui.LocalCodeHighlighter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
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
            // Shares older than a day go; off the main thread, they may be many.
            lifecycleScope.launch(Dispatchers.IO) { sweepShared(applicationContext) }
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
        val address = intent.getStringExtra(EXTRA_HOST) ?: return
        val collie = (Collie.boot(this) as? Boot.Ready)?.collie ?: return
        lifecycleScope.launch {
            (collie.addHost(address) as? Got.Failed)?.let { Log.w("collie", "adding $address: ${it.why}") }
        }
    }

    private companion object {
        const val EXTRA_HOST = "host"
    }
}

private enum class Tab(
    val label: Int,
    val icon: Int,
) {
    Inbox(R.string.tab_inbox, Icons.drawable.ic_inbox),
    Terminals(R.string.tab_terminals, Icons.drawable.ic_square_terminal),
    Hosts(R.string.tab_hosts, Icons.drawable.ic_server),
}

private fun sessionRoute(
    host: String,
    session: String,
) = "session/$host/$session"

private fun changesRoute(
    host: String,
    session: String,
) = "changes/$host/$session"

/** The viewer on [source], at [line], opened from session [from]: each part of it an argument. */
private fun viewRoute(
    host: String,
    source: FileSource,
    line: Int?,
    from: String?,
): String {
    val args =
        buildList {
            fun put(
                name: String,
                value: Any,
            ) = add("$name=${Uri.encode(value.toString())}")
            put("path", source.path)
            when (source) {
                is FileSource.Workspace -> {
                    put("kind", "workspace")
                    put("session", source.session)
                    put("root", source.root)
                }
                is FileSource.Absolute -> put("kind", "absolute")
                is FileSource.Revision -> {
                    put("kind", "revision")
                    put("session", source.session)
                    put("at", source.at)
                }
                is FileSource.Captured -> {
                    put("kind", "captured")
                    put("key", source.key)
                }
                is FileSource.TermImage -> {
                    put("kind", "termimage")
                    put("terminal", source.terminal)
                    put("key", source.key)
                }
            }
            line?.let { put("line", it) }
            from?.let { put("from", it) }
        }
    return "view/$host?" + args.joinToString("&")
}

/** The source a viewer route names; `null` for one malformed. */
private fun viewed(args: android.os.Bundle?): FileSource? {
    val path = args?.getString("path") ?: return null
    return when (args.getString("kind")) {
        "workspace" ->
            FileSource.Workspace(args.getString("session") ?: return null, args.getInt("root").coerceAtLeast(0), path)
        "absolute" -> FileSource.Absolute(path)
        "revision" ->
            FileSource.Revision(
                args.getString("session") ?: return null,
                args.getString("at") ?: return null,
                path,
            )
        "captured" -> FileSource.Captured(args.getString("key") ?: return null, path)
        "termimage" ->
            FileSource.TermImage(
                args.getInt("terminal").takeIf { it >= 0 } ?: return null,
                args.getString("key") ?: return null,
                path,
            )
        else -> null
    }
}

private const val HOME = "home"

private const val TAB_FADE_MS = 150

/**
 * The three tabs and their bar are one destination, so a screen opened from
 * a tab covers the bar and going back, by button or gesture, uncovers home
 * already laid out: nothing appears or moves when the back lands.
 */
@Composable
private fun App(
    collie: Collie,
    navigator: NavHostController,
) {
    NavHost(
        navigator,
        startDestination = HOME,
        enterTransition = { openEnter() },
        exitTransition = { openExit() },
        popEnterTransition = { backEnter() },
        popExitTransition = { backExit() },
        // Navigation's own gesture default shrinks to 70% and cuts at the
        // end: the gesture scrubs the same motion the button plays.
        predictivePopEnterTransition = { backEnter() },
        predictivePopExitTransition = { backExit() },
    ) {
        composable(HOME) {
            Home(
                collie,
                openSession = { host, session -> navigator.navigate(sessionRoute(host, session)) },
                openRun = { host, run -> navigator.navigate("run/$host/$run") },
                openTerminal = { host, terminal -> navigator.navigate("terminal/$host/$terminal") },
                openDesktop = { host -> navigator.navigate("desktop/$host") },
                openLicences = { navigator.navigate("licences") },
            )
        }
        composable("terminal/{host}/{terminal}") { back ->
            val args = back.arguments
            Pushed {
                val host = args?.getString("host").orEmpty()
                val terminal = args?.getString("terminal")?.toIntOrNull() ?: 0
                TerminalScreen(
                    collie,
                    host = host,
                    terminal = terminal,
                    onBack = { navigator.popBackStack() },
                    onImage = { key ->
                        val source = FileSource.TermImage(terminal, key, "terminal-${key.take(12)}.png")
                        navigator.navigate(viewRoute(host, source, null, null))
                    },
                )
            }
        }
        composable("licences") { Pushed { LicencesScreen(onBack = { navigator.popBackStack() }) } }
        composable("desktop/{host}") { back ->
            Pushed {
                DesktopScreen(
                    collie,
                    host = back.arguments?.getString("host").orEmpty(),
                    onBack = { navigator.popBackStack() },
                )
            }
        }
        composable("session/{host}/{session}") { back ->
            val args = back.arguments
            Pushed {
                SessionScreen(
                    collie,
                    host = args?.getString("host").orEmpty(),
                    session = args?.getString("session").orEmpty(),
                    onBack = { navigator.popBackStack() },
                    onOpen = { host, session ->
                        navigator.popBackStack()
                        navigator.navigate(sessionRoute(host, session))
                    },
                    onChanges = {
                        navigator.navigate(
                            changesRoute(args?.getString("host").orEmpty(), args?.getString("session").orEmpty()),
                        )
                    },
                    onView = { source, line ->
                        navigator.navigate(
                            viewRoute(args?.getString("host").orEmpty(), source, line, args?.getString("session")),
                        )
                    },
                    onTerminal = { host, terminal -> navigator.navigate("terminal/$host/$terminal") },
                )
            }
        }
        composable("run/{host}/{run}") { back ->
            val args = back.arguments
            val host = args?.getString("host").orEmpty()
            Pushed {
                RunScreen(
                    collie,
                    host = host,
                    run = args?.getString("run").orEmpty(),
                    onBack = { navigator.popBackStack() },
                    onOpen = { navigator.navigate(sessionRoute(host, it)) },
                    onChanges = { navigator.navigate(changesRoute(host, it)) },
                )
            }
        }
        composable("changes/{host}/{session}") { back ->
            val args = back.arguments
            val host = args?.getString("host").orEmpty()
            val session = args?.getString("session").orEmpty()
            Pushed {
                ChangesScreen(
                    collie,
                    host = host,
                    session = session,
                    onBack = { navigator.popBackStack() },
                    onView = { navigator.navigate(viewRoute(host, it, null, session)) },
                )
            }
        }
        composable(
            "view/{host}?kind={kind}&path={path}&session={session}&root={root}&at={at}&key={key}" +
                "&terminal={terminal}&line={line}&from={from}",
            arguments =
                listOf("kind", "path", "session", "at", "key", "from").map {
                    navArgument(it) {
                        type = NavType.StringType
                        nullable = true
                    }
                } +
                    listOf("root", "terminal", "line").map {
                        navArgument(it) {
                            type = NavType.IntType
                            defaultValue = -1
                        }
                    },
        ) { back ->
            val args = back.arguments
            val host = args?.getString("host").orEmpty()
            val from = args?.getString("from")
            val source = viewed(args)
            Pushed {
                if (source == null) {
                    navigator.popBackStack()
                    return@Pushed
                }
                ViewerScreen(
                    collie,
                    host = host,
                    source = source,
                    line = args?.getInt("line")?.takeIf { it > 0 },
                    session = from,
                    onBack = { navigator.popBackStack() },
                    onOpen = { navigator.navigate(viewRoute(host, it, null, from)) },
                )
            }
        }
    }
}

/**
 * A screen opened over home: opaque to the window's bottom edge, so home
 * never shows through under the gesture bar, with the bar's inset taken
 * here once. Screens draw their own top bars. Its shadow shows only while
 * it slides, as the edge of a sheet over home.
 */
@Composable
private fun Pushed(content: @Composable () -> Unit) {
    val bottom = WindowInsets.navigationBars.only(WindowInsetsSides.Bottom)
    Box(
        Modifier
            .fillMaxSize()
            .shadow(SHEET_SHADOW)
            .background(MaterialTheme.colorScheme.background)
            .windowInsetsPadding(bottom)
            .consumeWindowInsets(bottom),
    ) { content() }
}

@Composable
private fun Home(
    collie: Collie,
    openSession: (String, String) -> Unit,
    openRun: (String, String) -> Unit,
    openTerminal: (String, Int) -> Unit,
    openDesktop: (String) -> Unit,
    openLicences: () -> Unit,
) {
    var tab by rememberSaveable { mutableStateOf(Tab.Inbox) }
    // Each tab keeps its scroll and fields while another is shown.
    val saved = rememberSaveableStateHolder()
    // Back from another tab returns to the inbox; from the inbox it leaves.
    BackHandler(enabled = tab != Tab.Inbox) { tab = Tab.Inbox }
    Scaffold(
        bottomBar = {
            NavigationBar {
                for (each in Tab.entries) {
                    NavigationBarItem(
                        selected = tab == each,
                        onClick = { tab = each },
                        icon = { Icon(painterResource(each.icon), null) },
                        label = { Text(stringResource(each.label)) },
                    )
                }
            }
        },
    ) { padding ->
        // Only the bar's inset is taken here; tabs draw their own top bars.
        val inset = PaddingValues(bottom = padding.calculateBottomPadding())
        Crossfade(tab, Modifier.padding(inset).consumeWindowInsets(inset), tween(TAB_FADE_MS), label = "tab") {
            saved.SaveableStateProvider(it.name) {
                when (it) {
                    Tab.Inbox -> InboxScreen(collie, onOpen = openSession, onOpenRun = openRun)
                    Tab.Terminals -> TerminalsScreen(collie, onOpen = openTerminal)
                    Tab.Hosts -> HostsScreen(collie, onDesktop = openDesktop, onLicences = openLicences)
                }
            }
        }
    }
}

/** Code highlighted by the Rust core, in the design system's kinds. */
private val RustHighlighter =
    CodeHighlighter { code, source ->
        Highlights
            .of(
                code,
                when (source) {
                    is CodeSource.Fence -> Highlights.Source.Fence(source.info)
                    is CodeSource.File -> Highlights.Source.File(source.name)
                },
            ).map { token ->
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

private val SHEET_SHADOW = 12.dp
