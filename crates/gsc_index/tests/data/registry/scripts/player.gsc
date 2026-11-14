#using scripts\callbacks;

#namespace player;

function use_door( door )
{
	level callbacks::invoke( #"doors", #"open", door );
	callbacks::invoke( #"doors", #"close", door );
	callbacks::invoke( #"doors", self.key, door );
	callbacks::invoke( #"doors", #"lock", door );
}
