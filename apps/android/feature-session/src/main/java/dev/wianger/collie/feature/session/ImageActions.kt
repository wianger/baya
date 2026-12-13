package dev.wianger.collie.feature.session

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.core.content.FileProvider
import dev.wianger.collie.core.FileContent
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import dev.wianger.collie.ui.R as Icons

/** An image the viewer shows, saved where the person picks, or handed to another app. */
@Composable
internal fun ImageActions(
    image: FileContent.Image,
    name: String,
    snackbar: SnackbarHostState,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val saved = stringResource(R.string.viewer_saved)
    val notSaved = stringResource(R.string.viewer_not_saved)
    val noApp = stringResource(R.string.viewer_no_share)
    val save =
        rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(image.mime)) { uri ->
            if (uri == null) return@rememberLauncherForActivityResult
            scope.launch {
                val done =
                    withContext(Dispatchers.IO) {
                        try {
                            context.contentResolver.openOutputStream(uri)?.use { it.write(image.bytes) } != null
                        } catch (_: IOException) {
                            false
                        } catch (_: SecurityException) {
                            false
                        }
                    }
                snackbar.showSnackbar(if (done) saved else notSaved)
            }
        }
    IconButton(onClick = { save.launch(name) }) {
        Icon(painterResource(Icons.drawable.ic_download), stringResource(R.string.viewer_save))
    }
    val chooser = stringResource(R.string.viewer_share)
    IconButton(onClick = {
        scope.launch {
            val shared = withContext(Dispatchers.IO) { copyToShare(context, image.bytes, name) }
            if (shared == null) {
                snackbar.showSnackbar(notSaved)
                return@launch
            }
            val uri = FileProvider.getUriForFile(context, "${context.packageName}.shared", shared)
            val send =
                Intent(Intent.ACTION_SEND)
                    .setType(image.mime)
                    .putExtra(Intent.EXTRA_STREAM, uri)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            send.clipData = ClipData.newRawUri(name, uri)
            try {
                context.startActivity(Intent.createChooser(send, chooser))
            } catch (_: ActivityNotFoundException) {
                snackbar.showSnackbar(noApp)
            }
        }
    }) {
        Icon(painterResource(Icons.drawable.ic_share), chooser)
    }
}

/** [bytes] as [name] in the folder the app shares from, which holds only the last one shared. */
private fun copyToShare(
    context: Context,
    bytes: ByteArray,
    name: String,
): File? =
    try {
        val dir = File(context.cacheDir, "shared")
        dir.deleteRecursively()
        dir.mkdirs()
        File(dir, name.substringAfterLast('/').ifEmpty { "image" }).apply { writeBytes(bytes) }
    } catch (_: IOException) {
        null
    }
