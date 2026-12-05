use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use eframe::egui;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

pub struct Terminal {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    screen: Arc<Mutex<vt100::Parser>>,
    size: (u16, u16),
}

fn dimensions(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

impl Terminal {
    pub fn open(ctx: egui::Context) -> Result<Self> {
        let pair = native_pty_system().openpty(dimensions(24, 80))?;
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let command = if cfg!(windows) {
            CommandBuilder::new("powershell.exe")
        } else {
            CommandBuilder::new_default_prog()
        };
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(24, 80, 0)));
        let terminal = Self {
            master: pair.master,
            writer,
            child,
            screen: screen.clone(),
            size: (24, 80),
        };
        thread::Builder::new()
            .name("terminal-output".into())
            .spawn(move || {
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(count) => {
                            screen.lock().unwrap().process(&bytes[..count]);
                            ctx.request_repaint();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                ctx.request_repaint();
            })?;
        Ok(terminal)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        if self.size != (rows, cols) {
            self.master.resize(dimensions(rows, cols))?;
            self.screen.lock().unwrap().set_size(rows, cols);
            self.size = (rows, cols);
        }
        Ok(())
    }

    pub fn contents(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    pub fn send(&mut self, input: &[u8]) -> Result<()> {
        self.writer.write_all(input)?;
        self.writer.flush()?;
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}
