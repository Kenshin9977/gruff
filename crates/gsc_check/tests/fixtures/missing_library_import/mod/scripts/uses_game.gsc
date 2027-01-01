#using scripts\game_main;

#namespace uses_game;

function main()
{
	game_main::start();
	nobody_defines_this();   // B001: only the game's own file misses an import
}
