//! Light sequencers, from the script to the lamps.

use std::rc::Rc;

use vpin::vpx::collection::Collection;
use vpin::vpx::gameitem::GameItemEnum;
use vpin::vpx::gameitem::light::Light;
use vpin::vpx::gameitem::lightsequencer::LightSequencer;
use vpin::vpx::gameitem::vertex2d::Vertex2D;
use vpw_game::{Game, NoLibraries, Resources};

const LAMPS: [(&str, f32); 3] = [("Near", 1900.0), ("Middle", 1000.0), ("Far", 100.0)];

/// Three lamps up the table, and a sequencer over them.
fn game(play: &str) -> Game {
    let mut table = vpin::vpx::VPX::default();
    (table.gamedata.right, table.gamedata.bottom) = (1000.0, 2000.0);
    for (name, y) in LAMPS {
        table.gameitems.push(GameItemEnum::Light(Light {
            name: name.into(),
            center: Vertex2D { x: 500.0, y },
            state: Some(0.0),
            intensity: 1.0,
            ..Default::default()
        }));
    }
    table
        .gameitems
        .push(GameItemEnum::LightSequencer(LightSequencer {
            name: "Attract".into(),
            collection: "Lamps".into(),
            pos_x: 500.0,
            pos_y: 1000.0,
            update_interval: 10,
            ..Default::default()
        }));
    table.collections.push(Collection {
        name: "Lamps".into(),
        items: LAMPS.map(|(name, _)| name.to_owned()).into(),
        fire_events: false,
        stop_single_events: false,
        group_elements: false,
    });
    table.gamedata.code = format!(
        "Option Explicit\nDim finished\nSub Table1_Init()\n{play}\nEnd Sub\n\
         Sub Attract_PlayDone()\nfinished = finished + 1\nEnd Sub\n\
         Sub Stop_It()\nAttract.StopPlay\nEnd Sub\n"
    )
    .as_bytes()
    .into();
    let mut scene = vpw_table::geometry::extract(&table);
    let mut game =
        Game::load(&table, &mut scene, Resources::new(Rc::new(NoLibraries))).expect("a table");
    game.start().expect("Init");
    game
}

fn run(game: &mut Game, milliseconds: usize) {
    for elapsed in 1..=milliseconds {
        game.step();
        if elapsed % 10 == 0 {
            game.new_frame();
        }
    }
}

fn lit(game: &Game) -> [bool; 3] {
    LAMPS.map(|(name, _)| game.items().get(name).unwrap().light_state() != 0)
}

fn finished(game: &Game) -> i32 {
    game.script()
        .get_global("finished")
        .unwrap()
        .to_int()
        .unwrap()
}

#[test]
fn a_sweep_lights_the_lamps_in_order_and_says_when_it_is_done() {
    let mut game = game("Attract.Play SeqUpOn");
    run(&mut game, 200);
    assert_eq!(lit(&game), [true, false, false]);
    run(&mut game, 500);
    assert_eq!(lit(&game), [true, true, false]);
    run(&mut game, 260);
    assert_eq!(lit(&game), [true, true, true]);
    assert_eq!(finished(&game), 0);
    run(&mut game, 200);
    assert_eq!(lit(&game), [false; 3], "the script's own state is back");
    assert_eq!(finished(&game), 1);
}

#[test]
fn a_tail_puts_the_lamps_out_behind_the_front() {
    let mut game = game("Attract.Play SeqUpOn, 20");
    run(&mut game, 200);
    assert_eq!(lit(&game), [true, false, false]);
    run(&mut game, 500);
    assert_eq!(lit(&game), [false, true, false]);
}

#[test]
fn queued_sequences_play_one_after_the_other() {
    let mut game = game("Attract.Play SeqUpOn, 0, 2\nAttract.Play SeqDownOn");
    run(&mut game, 3000);
    assert_eq!(finished(&game), 0);
    run(&mut game, 300);
    assert_eq!(finished(&game), 1);
}

#[test]
fn what_the_script_writes_during_a_sequence_shows_once_it_stops() {
    let mut game = game("Near.State = 1\nAttract.Play SeqAllOff\nFar.State = 1");
    run(&mut game, 100);
    assert_eq!(lit(&game), [false; 3]);
    game.script_mut().call("Stop_It", &[]).unwrap();
    assert_eq!(lit(&game), [true, false, true]);
    assert_eq!(finished(&game), 0, "stopping is not finishing");
}

#[test]
fn blinking_switches_every_lamp_on_then_off() {
    let mut game = game("Attract.Play SeqBlinking, 0, 2, 100");
    run(&mut game, 60);
    assert_eq!(lit(&game), [true; 3]);
    run(&mut game, 100);
    assert_eq!(lit(&game), [false; 3]);
}
