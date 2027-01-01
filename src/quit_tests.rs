// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
//! Ctrl+Q y el menú de AURUM sobre la ventana real, sin pantalla.

use std::rc::Rc;

use slint::platform::PointerEventButton;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PlatformError, SharedString};

use crate::AppWindow;

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// Cada test corre en su hilo, y la plataforma de Slint es por hilo.
fn window() -> AppWindow {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let window = AppWindow::new().unwrap();
    // Sin tamaño, el buscador no existe para el foco.
    window
        .window()
        .set_size(slint::PhysicalSize::new(1280, 800));
    window.show().unwrap();
    window
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    assert!(window.window().is_visible());
    window
}

fn key(window: &AppWindow, text: impl Into<SharedString>, down: bool) {
    let text = text.into();
    window.window().dispatch_event(if down {
        WindowEvent::KeyPressed { text }
    } else {
        WindowEvent::KeyReleased { text }
    });
}

fn ctrl(window: &AppWindow, letter: &str) {
    key(window, Key::Control, true);
    key(window, letter, true);
    key(window, letter, false);
    key(window, Key::Control, false);
}

#[test]
fn ctrl_q_closes_from_the_main_view() {
    let window = window();
    ctrl(&window, "q");
    assert!(!window.window().is_visible());
}

#[test]
fn ctrl_q_closes_while_typing_in_the_search_field() {
    let window = window();
    ctrl(&window, "f");
    // Con el foco en el buscador las letras no son atajos.
    key(&window, "m", true);
    let typed = window.global::<crate::TrackListState>().get_filter_text();
    assert_eq!(typed.as_str(), "m", "el foco no llegó al buscador");
    ctrl(&window, "q");
    assert!(!window.window().is_visible());
}

#[test]
fn ctrl_q_closes_with_about_or_settings_open() {
    let window = window();
    window.set_show_config(true);
    ctrl(&window, "q");
    assert!(!window.window().is_visible());
    window.show().unwrap();
    window.set_show_config(false);
    window.set_show_settings(true);
    ctrl(&window, "q");
    assert!(!window.window().is_visible());
}

fn click(window: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window
        .window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

/// El nombre AURUM y las entradas del menú, en una ventana de 1280.
/// Menú en y=50, relleno 6, ítems de 36 con 2 de separación y un separador de 1.
const BRAND: (f32, f32) = (60.0, 28.0);
const ABOUT_ENTRY: (f32, f32) = (60.0, 74.0);
const CONFIG_ENTRY: (f32, f32) = (60.0, 112.0);
const QUIT_ENTRY: (f32, f32) = (60.0, 153.0);

fn open_menu(window: &AppWindow) {
    click(window, BRAND.0, BRAND.1);
    assert!(window.get_show_menu(), "el clic en AURUM no abrió el menú");
}

#[test]
fn the_brand_opens_the_menu_and_quit_closes_the_app() {
    let window = window();
    assert!(!window.get_show_menu());
    open_menu(&window);
    click(&window, QUIT_ENTRY.0, QUIT_ENTRY.1);
    assert!(!window.window().is_visible());
}

#[test]
fn escape_closes_the_menu_and_ctrl_q_still_quits() {
    let window = window();
    open_menu(&window);
    key(&window, Key::Escape, true);
    assert!(!window.get_show_menu() && window.window().is_visible());
    open_menu(&window);
    ctrl(&window, "q");
    assert!(!window.window().is_visible());
}

#[test]
fn a_click_outside_closes_the_menu_without_quitting() {
    let window = window();
    open_menu(&window);
    click(&window, 640.0, 400.0);
    assert!(!window.get_show_menu() && window.window().is_visible());
    // Donde estaba la entrada ya no hay nada que salga.
    click(&window, QUIT_ENTRY.0, QUIT_ENTRY.1);
    assert!(window.window().is_visible());
}

#[test]
fn the_menu_opens_about_and_config_and_ctrl_comma_opens_config() {
    let window = window();
    open_menu(&window);
    click(&window, ABOUT_ENTRY.0, ABOUT_ENTRY.1);
    assert!(!window.get_show_menu());
    assert!(window.get_show_settings(), "Acerca de no abrió");
    window.set_show_settings(false);
    open_menu(&window);
    click(&window, CONFIG_ENTRY.0, CONFIG_ENTRY.1);
    assert!(!window.get_show_menu());
    assert!(window.get_show_config(), "Configuración no abrió");
    window.set_show_config(false);
    ctrl(&window, ",");
    assert!(window.get_show_config(), "Ctrl+, no abrió Configuración");
}
