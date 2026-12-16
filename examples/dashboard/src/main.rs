//! A tiny game loop with a player position, a menu and live-editable fields.
mod view;

use recast_state::{Fields, Selection, Session};
use std::{
    io::{self, BufRead},
    sync::mpsc,
    thread,
    time::Duration,
};

#[derive(Clone)]
struct World {
    position: i32,
    menu: Selection,
    fields: Fields,
}

impl World {
    fn new() -> Self {
        Self {
            position: 40,
            menu: Selection::new("settings/audio/device"),
            fields: Fields::default(),
        }
    }

    fn apply(&mut self, command: &str) {
        let (verb, arg) = command.split_once(' ').unwrap_or((command, ""));
        match verb {
            "walk" => self.position += arg.parse::<i32>().unwrap_or(1),
            "open" => self.menu = Selection::new(arg),
            "volume" => *self.fields.field::<u8>("volume") = arg.parse().unwrap_or(50),
            _ => eprintln!("Use walk 3, open settings/audio, volume 80 or quit"),
        }
    }

    fn checkpoint(&self) -> Vec<u8> {
        let volume = self.fields.get::<u8>("volume").copied().unwrap_or(50);
        format!("{}\n{}\n{volume}", self.position, self.menu.path()).into_bytes()
    }

    fn restore(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.split('\n');
        let mut world = Self::new();
        world.position = lines.next()?.parse().ok()?;
        world.menu = Selection::new(lines.next()?);
        *world.fields.field::<u8>("volume") = lines.next()?.parse().ok()?;
        Some(world)
    }
}

fn main() -> io::Result<()> {
    let session = Session::current();
    let mut world = match session.restore()? {
        None => World::new(),
        Some(data) => World::restore(&data).ok_or(io::ErrorKind::InvalidData)?,
    };
    let mut once = session.is_preview();
    for arg in std::env::args().skip(1) {
        if arg == "--once" {
            once = true;
        } else {
            world.apply(&arg);
        }
    }
    if once {
        println!("{}", view::draw(&mut world));
        return Ok(());
    }

    let (send, commands) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let mut previous = String::new();
    loop {
        for command in commands.try_iter() {
            if command == "quit" {
                return Ok(());
            }
            world.apply(&command);
        }
        let frame = view::draw(&mut world);
        if frame != previous {
            println!("{frame}");
            previous = frame;
        }
        if let Err(error) = session.offer(|| world.checkpoint()) {
            eprintln!("Checkpoint unavailable. {error}");
        }
        thread::sleep(Duration::from_millis(8));
    }
}
