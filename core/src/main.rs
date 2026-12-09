//! Точка входа процесса `aurora`.
//!
//! PHASE-00: процесс только сообщает версию и завершается.
//! Запуск ядра (Bootstrap Manager) появится в PHASE-01.

fn main() {
    println!("{} {}", aurora_core::COMPONENT_NAME, aurora_core::VERSION);
}
