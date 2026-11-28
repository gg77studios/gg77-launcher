mod packages;

use serde::Serialize;
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

/// Script injetado em toda página aberta numa janela de jogo: expõe `window.GG77`.
const SDK: &str = include_str!("sdk.js");

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionEvent {
    game_id: String,
    seconds: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UnlockEvent {
    game_id: String,
    id: String,
    title: Option<String>,
    description: Option<String>,
    icon: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GameEvent {
    game_id: String,
}

use packages::slug;

fn clip(value: Option<String>, max: usize) -> Option<String> {
    value.map(|v| v.chars().take(max).collect())
}

/// Há janela de jogo aberta (fora a `except`, que está fechando)?
fn games_open(app: &AppHandle, except: &str) -> bool {
    app.webview_windows().keys().any(|l| l.starts_with("game-") && l != except)
}

/// O launcher foi "fechado" com jogo aberto e ficou escondido para continuar recebendo as
/// conquistas e o tempo da sessão. Quando o último jogo fecha, dá um instante para a janela
/// principal gravar a sessão e encerra o programa.
fn quit_if_hidden(app: &AppHandle, closing: &str) {
    let hidden = app.get_webview_window("main").is_some_and(|w| !w.is_visible().unwrap_or(true));
    if !hidden || games_open(app, closing) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2000));
        let still_hidden = app.get_webview_window("main").is_some_and(|w| !w.is_visible().unwrap_or(true));
        if still_hidden && !games_open(&app, "") {
            app.exit(0);
        }
    });
}

/// Traz a janela principal de volta (segunda abertura do launcher, ou depois de escondida).
fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Abre a janela do jogo (ou foca a que já está aberta) e mede a sessão.
fn open_game_window(app: &AppHandle, id: &str, url: WebviewUrl, title: &str) -> Result<(), String> {
    let label = format!("game-{id}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(());
    }

    let window = WebviewWindowBuilder::new(app, &label, url)
        .title(title)
        .inner_size(1280.0, 800.0)
        .min_inner_size(800.0, 560.0)
        .initialization_script(SDK)
        .build()
        .map_err(|e| e.to_string())?;

    let started = Instant::now();
    let handle = app.clone();
    let gid = id.to_string();
    let own_label = label.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::Destroyed = event {
            #[cfg(debug_assertions)]
            eprintln!("[gg77] sessão encerrada: {gid} ({} s)", started.elapsed().as_secs());
            let _ = handle.emit_to(
                "main",
                "game-closed",
                SessionEvent { game_id: gid.clone(), seconds: started.elapsed().as_secs() },
            );
            quit_if_hidden(&handle, &own_label);
        }
    });

    let _ = app.emit_to("main", "game-started", id.to_string());
    Ok(())
}

/// Jogo publicado na web: abre o endereço numa janela própria.
/// `async` de propósito: comando síncrono roda na thread principal e, no Windows,
/// criar a janela WebView2 dali trava (deadlock). Comando async roda fora dela.
#[tauri::command]
async fn launch_game(app: AppHandle, game_id: String, url: String, title: String) -> Result<(), String> {
    let id = slug(&game_id);
    if id.is_empty() {
        return Err("id de jogo inválido".into());
    }
    let parsed: Url = url.parse().map_err(|_| "endereço do jogo inválido".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("o endereço precisa começar com http ou https".into());
    }
    open_game_window(&app, &id, WebviewUrl::External(parsed), &title)
}

/// Jogo instalado: abre a versão ativa pelo protocolo `gg77game`.
/// `async` pelo mesmo motivo de `launch_game` (deadlock no Windows).
#[tauri::command]
async fn launch_installed_game(app: AppHandle, game_id: String, title: String) -> Result<(), String> {
    let id = slug(&game_id);
    if packages::active_root(&app, &id).is_none() {
        return Err("o jogo não está instalado".into());
    }
    let url: Url = format!("gg77game://localhost/{id}/index.html").parse().map_err(|_| "endereço inválido".to_string())?;
    open_game_window(&app, &id, WebviewUrl::CustomProtocol(url), &title)
}

#[tauri::command]
fn close_game(app: AppHandle, game_id: String) {
    if let Some(w) = app.get_webview_window(&format!("game-{}", slug(&game_id))) {
        let _ = w.close();
    }
}

fn game_of(window: &WebviewWindow) -> Result<String, String> {
    window
        .label()
        .strip_prefix("game-")
        .map(str::to_string)
        .ok_or_else(|| "só janelas de jogo podem chamar isso".to_string())
}

/// Chamado pelo jogo (via `window.GG77.unlock`). O jogo é identificado pela janela,
/// então uma página não consegue liberar conquista de outro jogo.
#[tauri::command]
fn unlock_achievement(
    window: WebviewWindow,
    id: String,
    title: Option<String>,
    description: Option<String>,
    icon: Option<String>,
) -> Result<(), String> {
    let game_id = game_of(&window)?;
    let id = slug(&id);
    if id.is_empty() {
        return Err("id de conquista inválido".into());
    }
    #[cfg(debug_assertions)]
    eprintln!("[gg77] conquista recebida: {game_id}/{id}");
    window
        .app_handle()
        .emit_to(
            "main",
            "achievement-unlocked",
            UnlockEvent {
                game_id,
                id,
                title: clip(title, 80),
                description: clip(description, 200),
                icon: clip(icon, 500),
            },
        )
        .map_err(|e| e.to_string())
}

/// O jogo avisa que precisa de versão nova (`window.GG77.requestUpdate()`);
/// a janela principal fecha o jogo, atualiza e abre de novo.
#[tauri::command]
fn request_game_update(window: WebviewWindow) -> Result<(), String> {
    let game_id = game_of(&window)?;
    #[cfg(debug_assertions)]
    eprintln!("[gg77] atualização pedida por {game_id}");
    window
        .app_handle()
        .emit_to("main", "game-update-requested", GameEvent { game_id })
        .map_err(|e| e.to_string())
}

/// Sessão da conta GG77, mantida pela janela principal (que renova o token de acesso).
/// Fica só na memória do Rust: a janela do jogo nunca vê este token.
#[derive(Default)]
struct HubSession {
    url: Option<String>,
    token: Option<String>,
}

type HubState = std::sync::Mutex<HubSession>;

#[tauri::command]
fn set_hub_session(state: tauri::State<'_, HubState>, url: Option<String>, token: Option<String>) {
    if let Ok(mut s) = state.lock() {
        s.url = url.filter(|u| u.starts_with("https://") || u.starts_with("http://"));
        s.token = token;
    }
}

#[derive(Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameSession {
    token: String,
    nickname: String,
}

/// Login único (`window.GG77.getSession()`): pede ao hub um token curto com este jogo como
/// audiência. Só para jogos instalados (pacote assinado), nunca para páginas da web abertas
/// como jogo.
#[tauri::command]
async fn get_game_session(window: WebviewWindow, state: tauri::State<'_, HubState>) -> Result<GameSession, String> {
    let game_id = game_of(&window)?;
    let url = window.url().map_err(|e| e.to_string())?;
    let installed = url.scheme() == "gg77game" || url.host_str() == Some("gg77game.localhost");
    if !installed {
        return Err("o login pelo launcher só vale para jogos instalados".into());
    }
    let (hub, token) = {
        let s = state.lock().map_err(|_| "sessão indisponível".to_string())?;
        (s.url.clone(), s.token.clone())
    };
    let (Some(hub), Some(token)) = (hub, token) else {
        return Err("entre na sua conta GG77 no launcher".into());
    };
    let resp = packages::http()
        .post(format!("{}/games/{}/session", hub.trim_end_matches('/'), game_id))
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("sem conexão com a conta GG77 ({e})"))?;
    match resp.status().as_u16() {
        200 => resp.json::<GameSession>().await.map_err(|_| "resposta inválida da conta GG77".to_string()),
        401 => Err("a sessão do launcher expirou; abra o launcher para renovar".into()),
        404 => Err("este jogo não entra pela conta GG77".into()),
        code => Err(format!("a conta GG77 respondeu {code}")),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // um launcher só: dois abertos dividiriam o gg77.json (o último a gravar apaga o tempo de
        // jogo do outro) e o refresh token (um renova e o outro acaba deslogando os dois).
        // Precisa ser o primeiro plugin registrado.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .manage(HubState::default())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        // arquivos dos jogos instalados: gg77game://localhost/<jogo>/<caminho>
        // (no Windows o WebView2 expõe como http://gg77game.localhost/<jogo>/<caminho>)
        .register_asynchronous_uri_scheme_protocol("gg77game", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            let range = request.headers().get("range").and_then(|v| v.to_str().ok()).map(str::to_string);
            // fila de trabalho do runtime em vez de uma thread nova por arquivo
            tauri::async_runtime::spawn_blocking(move || {
                let served = packages::serve(&app, &path, range.as_deref());
                let mut response = tauri::http::Response::builder()
                    .status(served.status)
                    .header("Content-Type", served.mime)
                    .header("Accept-Ranges", "bytes")
                    .header("Cache-Control", "no-cache");
                if let Some(content_range) = &served.content_range {
                    response = response.header("Content-Range", content_range);
                }
                responder.respond(response.body(served.body).expect("resposta válida"));
            });
        })
        .invoke_handler(tauri::generate_handler![
            launch_game,
            launch_installed_game,
            close_game,
            unlock_achievement,
            request_game_update,
            set_hub_session,
            get_game_session,
            packages::check_game,
            packages::install_game,
            packages::uninstall_game,
            packages::verify_game,
        ])
        .setup(|_app| {
            // Fechar o launcher com jogo aberto só esconde a janela: ela é quem recebe as
            // conquistas e o tempo da sessão. O programa encerra quando o último jogo fechar.
            if let Some(main) = _app.get_webview_window("main") {
                let handle = _app.handle().clone();
                let window = main.clone();
                main.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        if games_open(&handle, "") {
                            api.prevent_close();
                            let _ = window.hide();
                        }
                    }
                });
            }
            // Autotestes (só em desenvolvimento):
            // GG77_AUTOTEST_URL=<página> abre a página como jogo e fecha depois de 8 s.
            // GG77_AUTOTEST_MANIFEST=<manifesto> instala o pacote do jogo "autoteste" e abre a versão instalada.
            #[cfg(debug_assertions)]
            {
                let app = _app.handle().clone();
                if let Ok(url) = std::env::var("GG77_AUTOTEST_URL") {
                    tauri::async_runtime::spawn(async move {
                        std::thread::sleep(std::time::Duration::from_secs(4));
                        let r = launch_game(app.clone(), "autoteste".into(), url, "Autoteste".into()).await;
                        eprintln!("[gg77] autoteste: janela aberta {r:?}");
                        std::thread::sleep(std::time::Duration::from_secs(8));
                        close_game(app, "autoteste".into());
                        eprintln!("[gg77] autoteste: janela fechada");
                    });
                } else if let Ok(manifest) = std::env::var("GG77_AUTOTEST_MANIFEST") {
                    tauri::async_runtime::spawn(async move {
                        std::thread::sleep(std::time::Duration::from_secs(4));
                        let r = packages::install_game(app.clone(), "autoteste".into(), manifest).await;
                        eprintln!("[gg77] autoteste: instalação {r:?}");
                        // GG77_AUTOTEST_UPDATE=<manifesto da versão seguinte>: atualiza em seguida (patch)
                        if let Ok(update) = std::env::var("GG77_AUTOTEST_UPDATE") {
                            let r = packages::install_game(app.clone(), "autoteste".into(), update).await;
                            eprintln!("[gg77] autoteste: atualização {r:?}");
                        }
                        let r = launch_installed_game(app.clone(), "autoteste".into(), "Autoteste".into()).await;
                        eprintln!("[gg77] autoteste: janela aberta {r:?}");
                        std::thread::sleep(std::time::Duration::from_secs(8));
                        close_game(app, "autoteste".into());
                        eprintln!("[gg77] autoteste: janela fechada");
                    });
                }
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o launcher");
}
