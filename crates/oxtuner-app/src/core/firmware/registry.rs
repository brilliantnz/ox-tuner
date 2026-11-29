//! Resolving signatures, caching definitions and downloading on consent.

use super::*;

/// Re-offers the definition for a signature the scan already detected.
///
/// Used when the user returns to Auto: the detection is on screen, but the
/// download prompt was dropped while the manual tab was active. An unserved
/// detection comes back as the same upload hint the scan showed.
pub(crate) fn resolve(signature: &str, cx: &mut App) {
    match classify(signature) {
        Verdict::Served(resolved) => serve(resolved, signature, cx),
        Verdict::Unserved(reason) => {
            // The detection outlives the scan, so the round trip through the
            // Manual tab must land on the same instruction the scan showed.
            tracing::warn!(signature, reason, "no definition source for the signature");
            fail_detection(unsupported_message(signature), cx);
        }
        Verdict::Noise => {
            // Nothing set a detection without classifying it first, so this is
            // only reachable when the registry changed underneath one. Drop the
            // detection with the message, or the step would show an ECU and
            // "not an ECU" at the same time.
            cx.global_mut::<CoreService>().status.detected_firmware = None;
            fail_detection(t!("app.new_project.scan_not_ecu").to_string(), cx);
        }
    }
}

/// Ends detection with a visible reason.
pub(crate) fn fail_detection(message: String, cx: &mut App) {
    let status = &mut cx.global_mut::<CoreService>().status;
    status.firmware_error = Some(message);
    cx.refresh_windows();
}

/// Serves a resolved signature from the cache, or offers to download it.
///
/// The cache lookup hashes the definition, which can be a megabyte, so it runs
/// on the background executor and the answer is applied only while the same
/// detection is still on screen.
pub(crate) fn serve(resolved: ResolvedDefinition, signature: &str, cx: &mut App) {
    let directory = AppPaths::get(cx).registry_dir();
    let store = CacheStore::new(&directory);
    let path = store.definition_ini(&resolved.id);
    let verified = path.clone();
    let work =
        cx.background_spawn(async move { CacheStore::new(&directory).verify_file(&verified) });

    let signature = signature.to_owned();
    cx.spawn(async move |cx| {
        let cached = work.await;

        cx.update(|cx| {
            let current = cx
                .global::<CoreService>()
                .status
                .detected_firmware
                .as_ref()
                .is_some_and(|detected| detected.signature == signature);
            if !current {
                // A new scan or a manual pick replaced this detection while
                // the hash ran.
                return;
            }

            if cached {
                tracing::debug!(
                    signature,
                    path = %path.display(),
                    "the definition is cached"
                );
                finish(&path, cx);
                return;
            }

            cx.global_mut::<CoreService>().status.definition_download = Some(DefinitionDownload {
                signature,
                url: resolved.ini_url,
                id: resolved.id,
            });
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Starts the consented download on the background executor.
///
/// The fetch reports byte counts into shared progress state while a ticker
/// repaints the dialog; the completion applies only if no reset or newer
/// download replaced the progress handle meanwhile.
pub(crate) fn download(cx: &mut App) {
    let Some(prompt) = cx
        .global_mut::<CoreService>()
        .status
        .definition_download
        .take()
    else {
        return;
    };

    let progress = Arc::new(DownloadProgress::default());
    {
        let status = &mut cx.global_mut::<CoreService>().status;
        status.downloading_definition = true;
        status.download_progress = Some(Arc::clone(&progress));
        status.firmware_error = None;
    }

    let directory = AppPaths::get(cx).registry_dir();
    tracing::info!(
        signature = %prompt.signature,
        url = %prompt.url,
        "definition download started"
    );

    let fetch_progress = Arc::clone(&progress);
    let work = cx.background_spawn(async move {
        let client = BlockingClient::new(DOWNLOAD_TIMEOUT)?;
        let store = CacheStore::new(&directory);
        let registry = Registry::with_defaults();

        registry.ensure_definition(&client, &store, &prompt.id, &mut |done, total| {
            // The fetch runs on a background thread: only atomics cross over,
            // the UI reads them back on its own tick.
            fetch_progress.done.store(done, Ordering::Relaxed);
            fetch_progress
                .total
                .store(total.unwrap_or(0), Ordering::Relaxed);
        })
    });

    let tick_progress = Arc::clone(&progress);
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(PROGRESS_TICK).await;
            // The ticker follows the same handle the completion does: a
            // second download sets its own progress, and the old ticker must
            // not repaint for it.
            let running = cx.update(|cx| {
                let status = &cx.global::<CoreService>().status;
                let running = status.downloading_definition
                    && status
                        .download_progress
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &tick_progress));
                if running {
                    cx.refresh_windows();
                }
                running
            });
            if !running {
                break;
            }
        }
    })
    .detach();

    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = work.await;
        cx.update(|cx| {
            let current = cx.global::<CoreService>().status.download_progress.clone();

            // A reset or a newer download replaced the handle: this answer
            // belongs to a session that is already gone, so drop it.
            let fresh = match current {
                Some(current) => Arc::ptr_eq(&current, &progress),
                None => false,
            };
            if !fresh {
                return;
            }

            match result {
                Ok(path) => {
                    cx.global_mut::<CoreService>().status.clear_download();
                    finish(&path, cx);
                }
                Err(error) => {
                    let status = &mut cx.global_mut::<CoreService>().status;
                    status.clear_download();
                    status.firmware_error = Some(
                        t!(
                            "app.new_project.download_failed",
                            message = error.to_string()
                        )
                        .to_string(),
                    );
                    cx.refresh_windows();
                }
            }
        });
    })
    .detach();

    cx.refresh_windows();
}

/// Points the wizard back at the detected definition.
///
/// The manual pick replaces the inspected file, so switching back to Auto has
/// to inspect the detected one again or the step would show a preview that
/// belongs to the other source. Nothing happens when the current preview
/// already is the detected file, or when detection has not resolved one yet.
pub(crate) fn inspect_detected(cx: &mut App) {
    let (path, signature, may_offer) = {
        let status = &cx.global::<CoreService>().status;
        let Some(detected) = status.detected_firmware.as_ref() else {
            return;
        };

        (
            detected.definition.clone(),
            detected.signature.clone(),
            status.definition_download.is_none()
                && !status.downloading_definition
                && status.download_declined.as_deref() != Some(detected.signature.as_str()),
        )
    };

    let Some(path) = path else {
        // Leaving Auto cleared the prompt; returning must offer it again
        // instead of leaving the step with nothing to press.
        if may_offer {
            resolve(&signature, cx);
        }

        return;
    };

    let already_known = {
        let status = &cx.global::<CoreService>().status;

        status
            .inspected
            .as_ref()
            .is_some_and(|inspected| inspected.path == path)
            || status.inspect_pending.as_deref() == Some(path.as_path())
    };
    if already_known {
        return;
    }

    note_inspect_sent(&path, cx);
    inspect_definition(&path, cx);
}

/// Drops the prompt because the user switched source, not because they said no.
///
/// Looking at the Manual tab must not count as declining: returning to Auto
/// still offers the download the detection found.
pub(crate) fn drop_download(cx: &mut App) {
    let status = &mut cx.global_mut::<CoreService>().status;
    status.clear_download();
    cx.refresh_windows();
}

/// Drops a download the user declined.
pub(crate) fn skip_download(cx: &mut App) {
    let status = &mut cx.global_mut::<CoreService>().status;
    if let Some(prompt) = status.definition_download.take() {
        // A declined prompt stays declined while the same detection is on
        // screen; leaving Auto and coming back must not ask again.
        status.download_declined = Some(prompt.signature);
    }
    status.clear_download();
    cx.refresh_windows();
}

/// Hands the cached definition to the core and the wizard.
///
/// The serial moves with the send: an inspect failure that arrives after this
/// point belongs to this definition, and the render compares against it.
pub(crate) fn finish(path: &Path, cx: &mut App) {
    let status = &mut cx.global_mut::<CoreService>().status;
    if let Some(detected) = status.detected_firmware.as_mut() {
        detected.definition = Some(path.to_path_buf());
    }
    status.firmware_error = None;
    status.inspect_serial = status.failure_serial;
    status.inspect_pending = Some(path.to_path_buf());

    inspect_definition(path, cx);
    cx.refresh_windows();
}

/// Records that `path` was just sent for inspect.
///
/// The serial moves with the send: an inspect failure that arrives after this
/// point belongs to this definition, and the dialog compares against it. The
/// path is recorded too, because the last *answer* may describe another file
/// while this one is still in flight.
pub(crate) fn note_inspect_sent(path: &Path, cx: &mut App) {
    let status = &mut cx.global_mut::<CoreService>().status;
    status.inspect_serial = status.failure_serial;
    status.inspect_pending = Some(path.to_path_buf());
}
