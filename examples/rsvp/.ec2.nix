{
  project = "rsvp";
  host = "rsvp";              # nixosConfigurations.rsvp
  region = "us-east-2";
  instanceType = "t3.small";
  diskSizeGB = 20;
  ttl = "1d";                 # auto-destroy after a day (`ec2 gc`)
}
