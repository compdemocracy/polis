import { App } from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';
import { QuietBoxStack } from '../quietBox';

const stack = new QuietBoxStack(new App(), 'QuietTest', { env: { region: 'us-east-1' } });
const template = Template.fromStack(stack);
function properties(type: string) {
  const matches = Object.values(template.findResources(type));
  expect(matches).toHaveLength(1);
  return matches[0].Properties;
}

test('only a fixed private arm64 template is provisioned at deploy', () => {
  for (const type of ['Instance', 'EC2Fleet', 'InternetGateway', 'NatGateway', 'EIP', 'Route']) {
    template.resourceCountIs('AWS::EC2::' + type, 0);
  }
  const data = properties('AWS::EC2::LaunchTemplate').LaunchTemplateData;
  expect(data).toMatchObject({
    InstanceType: 'c7g.2xlarge', Placement: { Tenancy: 'default' },
    ImageId: expect.stringContaining('arm64'), InstanceInitiatedShutdownBehavior: 'terminate',
    MetadataOptions: { HttpTokens: 'required', HttpPutResponseHopLimit: 1 },
    NetworkInterfaces: [{ AssociatePublicIpAddress: false, DeleteOnTermination: true, PrivateIpAddress: '10.87.0.10' }],
    BlockDeviceMappings: [{ Ebs: { VolumeType: 'gp3', VolumeSize: 64, Encrypted: true, DeleteOnTermination: true } }],
  });
  expect(data.InstanceMarketOptions).toBeUndefined();
  expect(data.IamInstanceProfile.Arn).toBeDefined();
  expect(properties('AWS::EC2::SecurityGroup').SecurityGroupIngress).toBeUndefined();
  const boot = JSON.stringify(data.UserData);
  expect(boot.indexOf('shutdown -P +180')).toBeLessThan(boot.indexOf('dnf install'));
  expect(boot).toContain('trap finish EXIT');
});

test('the guest can only read input objects and publish results through an S3 gateway', () => {
  const role = properties('AWS::IAM::Role');
  expect(role.ManagedPolicyArns).toBeUndefined();
  expect(role.AssumeRolePolicyDocument.Statement[0].Principal.Service).toBe('ec2.amazonaws.com');
  const statements = properties('AWS::IAM::Policy').PolicyDocument.Statement;
  expect(statements.map((s: any) => s.Action).sort()).toEqual(['s3:GetObject', 's3:PutObject']);
  for (const s of statements) {
    expect(JSON.stringify(s.Resource)).toContain(s.Action === 's3:GetObject' ? '/inputs/*' : '/results/*');
  }
  const endpoint = properties('AWS::EC2::VPCEndpoint');
  expect(endpoint.VpcEndpointType).toBe('Gateway');
  expect(endpoint.PolicyDocument.Statement).toHaveLength(3);
  for (const s of endpoint.PolicyDocument.Statement) {
    expect(s.Principal).toBe('*');
    expect(s.Action).toMatch(/^s3:(Get|Put)Object$/);
    if (!s.Condition) expect(JSON.stringify(s.Resource)).toContain('al2023-repos-');
    else expect(s.Condition.ArnEquals['aws:PrincipalArn']).toBeDefined();
  }
  const bucket = properties('AWS::S3::Bucket');
  expect(bucket.PublicAccessBlockConfiguration.BlockPublicPolicy).toBe(true);
  expect(bucket.LifecycleConfiguration.Rules).toEqual(expect.arrayContaining([
    expect.objectContaining({ Prefix: 'admission/', ExpirationInDays: 62 }),
    expect.objectContaining({ Prefix: 'results/', ExpirationInDays: 7 }),
  ]));
});
